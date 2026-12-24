//! The node dashboard: polls every node through the gateway, keeps a week of readings and
//! shows them in a web page.
//!
//! Flash the `gateway_node` example on the gateway board and `rx_node` on the nodes, then:
//!
//! ```text
//! cargo run --example telemetry_dashboard                            # http://127.0.0.1:8080
//! cargo run --example telemetry_dashboard -- --simulate              # no hardware needed
//! cargo run --example telemetry_dashboard -- --bind 0.0.0.0:8080     # open it to your network
//! ```
//!
//! - Looks for the nodes in `AVAILABLE_NODES` at startup, every 6 hours, and when you
//!   press "Scan now".
//! - Asks each online node for its telemetry every 30 s.
//! - The page has a tile per node with an online / offline indicator, its latest readings
//!   and a label you can edit. Open a tile for how long the node has been online, its
//!   last ACK or NACK (with the reason), charts and the command log.
//!
//! The work is done in `node_orchestrator::monitor`. `docs/dashboard.md` explains how to
//! add a sensor.

use std::env;
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, mpsc};
use std::thread;

use node_orchestrator::client::DEFAULT_TIMEOUT;
use node_orchestrator::monitor::now_ms;
use node_orchestrator::monitor::poller::{Clock, Config, Connect, Connection, Poller, SharedView};
use node_orchestrator::monitor::simulate::SimulatedGateway;
use node_orchestrator::monitor::store::Store;
use node_orchestrator::monitor::web::{AppState, router};
use node_orchestrator::{GatewayClient, find_gateway_port};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

/// Printed for `-h` / `--help`.
const USAGE: &str = "\
Poll the radio nodes and show their telemetry in a web page.

Usage: telemetry_dashboard [options]

Options:
  -p, --port PORT         Gateway serial port, such as COM4 or /dev/ttyACM0.
                          If omitted, the gateway is found by its USB ids.
      --bind ADDRESS      Address to serve the page on. Default: 127.0.0.1:8080,
                          which only this computer can open. Use 0.0.0.0:8080 to
                          open it to your network. There is no login, so only do
                          that on a network you trust.
      --db FILE           Database file. Default: data/telemetry.db, or
                          data/simulated.db with --simulate.
      --poll-secs N       Seconds between readings. Default: 30.
      --discover-hours N  Hours between searches for new nodes. Default: 6.
      --simulate          Use a pretend gateway with two nodes.
  -h, --help              Print this help and exit.
";

#[derive(Debug, PartialEq)]
struct Args {
    port: Option<String>,
    bind: SocketAddr,
    db: PathBuf,
    poll_ms: i64,
    discover_ms: i64,
    simulate: bool,
}

/// Parses a whole number of at least 1 and converts it to milliseconds.
fn parse_interval(flag: &str, value: &str, unit_ms: i64) -> Result<i64, Box<dyn Error>> {
    value
        .parse::<u32>()
        .ok()
        .filter(|number| *number > 0)
        .map(|number| i64::from(number) * unit_ms)
        .ok_or_else(|| format!("{flag} needs a whole number of at least 1, not {value:?}").into())
}

/// Values can follow their option or be joined to it, as in `--port=COM4`. If an option is
/// repeated, the last one is used.
fn parse_args(args: &[String]) -> Result<Args, Box<dyn Error>> {
    let mut port = None;
    let mut bind = SocketAddr::from(([127, 0, 0, 1], 8080));
    let mut db = None;
    let defaults = Config::default();
    let (mut poll_ms, mut discover_ms) = (defaults.poll_ms, defaults.discover_ms);
    let mut simulate = false;

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (flag, inline_value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        if flag == "--simulate" && inline_value.is_none() {
            simulate = true;
            continue;
        }
        if !matches!(
            flag,
            "-p" | "--port" | "--bind" | "--db" | "--poll-secs" | "--discover-hours"
        ) {
            return Err(format!("unknown option {arg:?}").into());
        }
        let value = inline_value
            .or_else(|| args.next().cloned())
            .ok_or_else(|| format!("{flag} needs a value"))?;
        match flag {
            "--bind" => {
                bind = value.parse().map_err(|_| {
                    format!("--bind needs an address and port such as 0.0.0.0:8080, not {value:?}")
                })?;
            }
            "--db" => db = Some(PathBuf::from(value)),
            "--poll-secs" => poll_ms = parse_interval(flag, &value, 1_000)?,
            "--discover-hours" => discover_ms = parse_interval(flag, &value, 3_600_000)?,
            _ => port = Some(value),
        }
    }

    // Keep pretend readings out of the real history.
    let default_db = if simulate {
        "data/simulated.db"
    } else {
        "data/telemetry.db"
    };
    let db = db.unwrap_or_else(|| default_db.into());
    Ok(Args {
        port,
        bind,
        db,
        poll_ms,
        discover_ms,
        simulate,
    })
}

/// Opens the gateway on `port`, or finds it by its USB ids.
fn open_gateway(port: Option<&str>) -> Result<Connection, String> {
    let name = match port {
        Some(name) => name.to_owned(),
        None => find_gateway_port()
            .map_err(|err| err.to_string())?
            .ok_or("no USB port matches the gateway")?,
    };
    let client =
        GatewayClient::open(&name, DEFAULT_TIMEOUT).map_err(|err| format!("{name}: {err}"))?;
    Ok(Connection {
        link: Box::new(client),
        name,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse_args(&args) {
        Ok(args) => args,
        Err(err) => {
            eprintln!("Error: {err}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), Box<dyn Error>> {
    let runtime = Runtime::new()?;
    // Take the address first: if the dashboard is already running, this fails before
    // anything touches the database or the gateway.
    let listener = runtime
        .block_on(TcpListener::bind(args.bind))
        .map_err(|err| format!("can't serve on {}: {err}", args.bind))?;
    let store = Store::open(&args.db)
        .map_err(|err| format!("can't open the database {}: {err}", args.db.display()))?;
    let store = Arc::new(store);

    let clock: Clock = Arc::new(now_ms);
    let connect: Connect = if args.simulate {
        let clock = clock.clone();
        Box::new(move || {
            let link = Box::new(SimulatedGateway::new(clock.clone()));
            Ok(Connection {
                link,
                name: "simulated".to_owned(),
            })
        })
    } else {
        let port = args.port;
        Box::new(move || open_gateway(port.as_deref()))
    };

    let config = Config {
        poll_ms: args.poll_ms,
        discover_ms: args.discover_ms,
        ..Config::default()
    };
    let view = SharedView::default();
    let poller = Poller::new(config, store.clone(), view.clone(), connect, clock)?;
    let (requests, receiver) = mpsc::channel();
    let poller = thread::spawn(move || poller.run(receiver));

    println!("Database: {}", args.db.display());
    println!(
        "Dashboard: http://{}  (Ctrl+C to stop)",
        listener.local_addr()?
    );
    let app = router(AppState {
        store,
        view,
        requests,
        poll_ms: args.poll_ms,
    });
    let result = runtime.block_on(async {
        tokio::select! {
            result = axum::serve(listener, app) => result,
            result = tokio::signal::ctrl_c() => result,
        }
    });

    // Open browser connections are tasks that hold a sender to the poller. Dropping the
    // runtime ends them, and the poller stops once every sender is gone.
    println!("Stopping");
    drop(runtime);
    poller
        .join()
        .map_err(|_| "the poller stopped unexpectedly")?;
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse_args(&args).map_err(|err| err.to_string())
    }

    #[test]
    fn defaults_are_local_only_and_30_seconds() {
        let args = parse(&[]).unwrap();
        assert!(args.bind.ip().is_loopback());
        assert_eq!((args.poll_ms, args.discover_ms), (30_000, 21_600_000));
        assert_eq!(args.db, PathBuf::from("data/telemetry.db"));
    }

    #[test]
    fn values_can_be_joined_or_separate() {
        let args = parse(&["--port=COM4", "--bind", "0.0.0.0:9000", "--poll-secs", "5"]).unwrap();
        assert_eq!(args.port.as_deref(), Some("COM4"));
        assert_eq!(args.bind.to_string(), "0.0.0.0:9000");
        assert_eq!(args.poll_ms, 5_000);
    }

    #[test]
    fn simulation_has_its_own_database() {
        assert_eq!(
            parse(&["--simulate"]).unwrap().db,
            PathBuf::from("data/simulated.db")
        );
        assert_eq!(
            parse(&["--simulate", "--db", "x.db"]).unwrap().db,
            PathBuf::from("x.db")
        );
    }

    #[test]
    fn bad_values_are_refused() {
        for args in [
            &["--poll-secs", "0"][..],
            &["--bind", "8080"],
            &["--port"],
            &["--nope"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
