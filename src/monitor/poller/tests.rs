use std::collections::HashSet;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use super::*;
use crate::protocol::NackReason;

const SECOND: i64 = 1_000;
const HOUR: i64 = 3_600 * SECOND;
const START: i64 = 1_000_000;

/// A gateway whose nodes can be switched on and off.
#[derive(Default)]
struct Gateway {
    alive: HashSet<u8>,
    sent: Vec<(u8, Command)>,
    /// Requests time out and the port can't be opened.
    unplugged: bool,
    telemetry: Vec<u8>,
    no_climate_sensor: bool,
}

struct FakeLink(Arc<Mutex<Gateway>>);

impl NodeLink for FakeLink {
    fn request(&mut self, command: Command, id: u8, _: &[u8]) -> Result<Vec<u8>, ClientError> {
        let mut gateway = self.0.lock().unwrap();
        if gateway.unplugged {
            return Err(ClientError::Io(io::ErrorKind::TimedOut.into()));
        }
        gateway.sent.push((id, command));
        if !gateway.alive.contains(&id) {
            return Err(ClientError::Nack(NackReason::NodeUnreachable));
        }
        match command {
            Command::Ping => Ok(vec![]),
            _ if gateway.no_climate_sensor => Err(ClientError::Nack(NackReason::Unsupported)),
            _ => Ok(gateway.telemetry.clone()),
        }
    }
}

struct Rig {
    gateway: Arc<Mutex<Gateway>>,
    time: Arc<AtomicI64>,
    store: Arc<Store>,
    view: SharedView,
    poller: Poller,
}

fn telemetry(temp: f32, humidity: f32) -> Vec<u8> {
    [temp.to_be_bytes(), humidity.to_be_bytes()].concat()
}

fn build(
    gateway: &Arc<Mutex<Gateway>>,
    time: &Arc<AtomicI64>,
    store: &Arc<Store>,
) -> (Poller, SharedView) {
    let view = SharedView::default();
    let connect = {
        let gateway = gateway.clone();
        Box::new(move || {
            if gateway.lock().unwrap().unplugged {
                return Err("gateway not found".to_owned());
            }
            Ok(Connection {
                link: Box::new(FakeLink(gateway.clone())),
                name: "FAKE".into(),
            })
        })
    };
    let clock = {
        let time = time.clone();
        Arc::new(move || time.load(Ordering::SeqCst))
    };
    let config = Config {
        nodes: vec![1, 2],
        // Only the first, so adding a sensor doesn't change what these tests expect.
        sensors: &SENSORS[..1],
        ..Config::default()
    };
    let poller = Poller::new(config, store.clone(), view.clone(), connect, clock).unwrap();
    (poller, view)
}

impl Rig {
    fn new(alive: &[u8]) -> Self {
        let gateway = Arc::new(Mutex::new(Gateway {
            alive: alive.iter().copied().collect(),
            telemetry: telemetry(21.5, 48.0),
            ..Gateway::default()
        }));
        let time = Arc::new(AtomicI64::new(START));
        let store = Arc::new(Store::in_memory().unwrap());
        let (poller, view) = build(&gateway, &time, &store);
        Self {
            gateway,
            time,
            store,
            view,
            poller,
        }
    }

    /// Replaces the poller with a new one on the same database, as a restart would.
    fn restart(&mut self) {
        (self.poller, self.view) = build(&self.gateway, &self.time, &self.store);
    }

    /// Runs the poller once a second for `seconds`, then returns what was sent.
    fn run(&mut self, seconds: i64) -> Vec<(u8, Command)> {
        self.gateway().sent.clear();
        for _ in 0..seconds {
            self.time.fetch_add(SECOND, Ordering::SeqCst);
            self.poller.tick();
        }
        self.gateway().sent.clone()
    }

    fn gateway(&self) -> std::sync::MutexGuard<'_, Gateway> {
        self.gateway.lock().unwrap()
    }

    fn node(&self, id: u8) -> NodeView {
        let view = self.view.read().unwrap();
        view.nodes
            .iter()
            .find(|node| node.id == id)
            .unwrap()
            .clone()
    }
}

#[test]
fn startup_pings_every_node_and_reads_the_ones_that_answer() {
    let mut rig = Rig::new(&[1]);
    let sent = rig.run(1);
    assert_eq!(
        sent,
        [
            (1, Command::Ping),
            (1, Command::GetTelemetry),
            (2, Command::Ping)
        ]
    );
    let node = rig.node(1);
    assert_eq!((node.status, node.found), (Status::Online, true));
    assert_eq!(node.readings["temp_c"].value, 21.5);
    let missing = rig.node(2);
    assert_eq!((missing.status, missing.found), (Status::Offline, false));
}

#[test]
fn online_node_is_read_every_30_seconds() {
    let mut rig = Rig::new(&[1, 2]);
    rig.run(1);
    let sent = rig.run(60);
    let reads = sent
        .iter()
        .filter(|sent| **sent == (1, Command::GetTelemetry))
        .count();
    assert_eq!(reads, 2);
}

#[test]
fn node_never_found_is_only_searched_for_every_6_hours() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    let asked = |sent: Vec<(u8, Command)>| sent.iter().filter(|sent| sent.0 == 2).count();
    assert_eq!(asked(rig.run(6 * 3_600 - 1)), 0);
    assert_eq!(asked(rig.run(1)), 1);
}

#[test]
fn found_node_that_goes_offline_recovers_within_a_poll() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    rig.gateway().alive.clear();
    rig.run(35);
    assert_eq!(rig.node(1).status, Status::Offline);
    rig.gateway().alive.insert(1);
    rig.run(30);
    assert_eq!(rig.node(1).status, Status::Online);
}

#[test]
fn a_missed_poll_is_checked_2_seconds_later() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    let online_since = rig.node(1).since;
    rig.gateway().alive.clear();
    rig.run(30);
    assert_eq!(rig.node(1).status, Status::Online);
    rig.gateway().alive.insert(1);
    let sent = rig.run(2);
    assert_eq!(sent, [(1, Command::Ping)]);
    assert_eq!(
        (rig.node(1).status, rig.node(1).since),
        (Status::Online, online_since)
    );
}

#[test]
fn unplugged_gateway_makes_nodes_unknown_until_it_returns() {
    let mut rig = Rig::new(&[1, 2]);
    rig.run(1);
    rig.gateway().unplugged = true;
    rig.run(31);
    assert_eq!(rig.node(1).status, Status::Unknown);
    assert_eq!(rig.node(2).status, Status::Unknown);
    assert!(!rig.view.read().unwrap().gateway.connected);
    let record = rig.node(1).last_reply.unwrap();
    assert_eq!(record.outcome, "ERROR");

    rig.gateway().unplugged = false;
    rig.run(6);
    assert_eq!(rig.node(1).status, Status::Online);
    assert!(rig.view.read().unwrap().gateway.connected);
}

#[test]
fn failed_sensor_is_reported_and_not_stored() {
    let mut rig = Rig::new(&[1]);
    rig.gateway().telemetry = telemetry(-1.0, -1.0);
    rig.run(1);
    let node = rig.node(1);
    assert_eq!(node.status, Status::Online);
    assert_eq!(node.faults, ["Temperature and humidity"]);
    assert!(rig.store.latest_samples(1).unwrap().is_empty());

    rig.gateway().telemetry = telemetry(20.0, 50.0);
    rig.run(30);
    assert!(rig.node(1).faults.is_empty());
}

#[test]
fn unsupported_sensor_is_not_asked_again_but_node_is_still_checked() {
    let mut rig = Rig::new(&[1]);
    rig.gateway().no_climate_sensor = true;
    rig.run(1);
    assert_eq!(rig.run(30), [(1, Command::Ping)]);
    assert_eq!(rig.node(1).status, Status::Online);
}

#[test]
fn nack_reason_is_shown_and_logged() {
    let mut rig = Rig::new(&[]);
    rig.run(1);
    let record = rig.node(1).last_reply.unwrap();
    assert_eq!(
        (record.command.as_str(), record.outcome.as_str()),
        ("Ping", "NACK")
    );
    assert_eq!(record.reason.as_deref(), Some("node did not answer"));
    assert_eq!(rig.store.commands(1, 10).unwrap(), [record]);
}

#[test]
fn restart_remembers_found_nodes_and_marks_the_gap_unknown() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    let stopped = START + SECOND;
    rig.time.store(START + HOUR, Ordering::SeqCst);
    rig.restart();
    assert!(rig.node(1).found);
    assert_eq!(rig.node(1).readings["temp_c"].value, 21.5);
    assert_eq!(
        rig.store.last_status(1).unwrap(),
        Some((stopped, Status::Unknown))
    );
    rig.run(1);
    assert_eq!(rig.node(1).since, Some(START + HOUR + SECOND));
}

#[test]
fn time_asleep_is_unknown() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    rig.time.fetch_add(HOUR, Ordering::SeqCst);
    rig.run(1);
    let timeline = rig.store.timeline(1, START, START + 2 * HOUR).unwrap();
    let statuses: Vec<_> = timeline
        .segments
        .iter()
        .map(|segment| segment.status)
        .collect();
    // The node answered in the same millisecond the sleep began, so it was never online
    // for any length of time before it.
    assert_eq!(statuses, [Status::Unknown, Status::Online]);
}

#[test]
fn polling_continues_after_the_clock_goes_back() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    rig.time.fetch_sub(HOUR / 60, Ordering::SeqCst);
    assert!(rig.run(1).contains(&(1, Command::GetTelemetry)));
}

#[test]
fn scan_finds_a_new_node_straight_away() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    rig.gateway().alive.insert(2);
    let result = rig.poller.scan().unwrap();
    assert_eq!(
        result,
        ScanResult {
            found: 2,
            expected: 2,
            online: 2
        }
    );
    assert!(rig.node(2).readings.contains_key("temp_c"));
}

#[test]
fn ping_reports_the_reply_or_the_missing_gateway() {
    let mut rig = Rig::new(&[1]);
    assert!(rig.poller.ping(1).is_err());
    rig.run(1);
    assert_eq!(rig.poller.ping(1).unwrap().outcome, "ACK");
}

#[test]
fn history_older_than_a_week_is_deleted() {
    let mut rig = Rig::new(&[1]);
    rig.run(1);
    rig.time.fetch_add(8 * 24 * HOUR, Ordering::SeqCst);
    rig.run(1);
    let oldest = rig.store.commands(1, 1_000).unwrap().last().unwrap().ts;
    assert!(oldest > START + 8 * 24 * HOUR);
}
