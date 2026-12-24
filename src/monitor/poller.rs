//! Polls the nodes. Runs on its own thread, which is the only user of the gateway: a
//! serial port can only be open once, and the gateway handles one request at a time.
//!
//! - Nodes that are online are asked for their readings every [`Config::poll_ms`].
//! - Nodes that were found before but are now offline are pinged at the same rate, so
//!   they recover quickly.
//! - Nodes that have never answered are only looked for every [`Config::discover_ms`], or
//!   when the user asks for a scan.

use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{Read, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::oneshot;

use super::CommandRecord;
use super::sensors::{Decoded, SENSORS, Sensor};
use super::store::Store;
use super::tracker::{Evidence, Status, Tracker, evidence};
use crate::client::{ClientError, GatewayClient};
use crate::protocol::{Command, NackReason};

/// How long after a missed request an online node is checked again.
const CHECK_MS: i64 = 2_000;
/// How often to try to open the gateway while it is disconnected.
const RECONNECT_MS: i64 = 5_000;
/// How often old history is deleted.
const PRUNE_MS: i64 = 3_600_000;
/// How long history is kept.
const KEEP_MS: i64 = 7 * 24 * 3_600_000;
/// The longest the poller waits before checking whether anything is due.
const MAX_WAIT: Duration = Duration::from_millis(500);

/// Sends a command to a node and returns its reply.
pub trait NodeLink: Send {
    fn request(
        &mut self,
        command: Command,
        node_id: u8,
        data: &[u8],
    ) -> Result<Vec<u8>, ClientError>;
}

impl<P: Read + Write + Send> NodeLink for GatewayClient<P> {
    fn request(
        &mut self,
        command: Command,
        node_id: u8,
        data: &[u8],
    ) -> Result<Vec<u8>, ClientError> {
        GatewayClient::request(self, command, node_id, data)
    }
}

/// An open gateway, and the name to show for it, such as `COM4`.
pub struct Connection {
    pub link: Box<dyn NodeLink>,
    pub name: String,
}

/// Opens the gateway. Called again after the connection is lost.
pub type Connect = Box<dyn FnMut() -> Result<Connection, String> + Send>;
/// Returns the time in UTC milliseconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Config {
    /// The node ids to expect.
    pub nodes: Vec<u8>,
    pub poll_ms: i64,
    pub discover_ms: i64,
    /// What to ask each node for.
    pub sensors: &'static [Sensor],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            nodes: crate::AVAILABLE_NODES.to_vec(),
            poll_ms: 30_000,
            discover_ms: 6 * 3_600_000,
            sensors: SENSORS,
        }
    }
}

/// Something the user asked for in the web page.
pub enum Request {
    Ping {
        node_id: u8,
        reply: oneshot::Sender<Result<CommandRecord, String>>,
    },
    Scan {
        reply: oneshot::Sender<Result<ScanResult, String>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScanResult {
    /// Nodes that have ever answered.
    pub found: usize,
    pub expected: usize,
    pub online: usize,
}

/// The current state of everything, shared with the web server.
#[derive(Debug, Clone, Default)]
pub struct View {
    pub gateway: GatewayView,
    pub nodes: Vec<NodeView>,
}

pub type SharedView = Arc<RwLock<View>>;

#[derive(Debug, Clone, Default, Serialize)]
pub struct GatewayView {
    pub connected: bool,
    /// The port name while connected.
    pub name: Option<String>,
    /// Why it isn't connected.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeView {
    pub id: u8,
    pub status: Status,
    /// When the status began. `None` for a node that has never been found.
    pub since: Option<i64>,
    /// The node has answered at least once, now or in an earlier run.
    pub found: bool,
    /// The gateway's `RX_NODES` doesn't include this node.
    pub not_configured: bool,
    pub last_seen: Option<i64>,
    pub last_reply: Option<CommandRecord>,
    /// The latest reading of each metric, by its key.
    pub readings: BTreeMap<String, Reading>,
    /// Names of sensors that aren't working.
    pub faults: Vec<&'static str>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Reading {
    pub ts: i64,
    pub value: f64,
}

/// What the poller keeps about a node besides what the page shows.
struct Node {
    view: NodeView,
    tracker: Tracker,
    /// When to check an online node that just missed a request.
    check_due: Option<i64>,
    /// Commands the node refused since it came online.
    refused: Vec<Command>,
}

/// What came of one request.
struct Outcome {
    record: CommandRecord,
    /// The node went from not online to online.
    came_online: bool,
}

pub struct Poller {
    config: Config,
    store: Arc<Store>,
    shared: SharedView,
    connect: Connect,
    clock: Clock,
    link: Option<Box<dyn NodeLink>>,
    gateway: GatewayView,
    nodes: Vec<Node>,
    last_tick: i64,
    next_connect: i64,
    next_poll: i64,
    next_discover: i64,
    next_prune: i64,
}

impl Poller {
    /// Loads what is known about each node from `store`. Sends nothing until the first
    /// [`Poller::tick`].
    pub fn new(
        config: Config,
        store: Arc<Store>,
        shared: SharedView,
        connect: Connect,
        clock: Clock,
    ) -> super::store::Result<Self> {
        let now = clock();
        for &id in &config.nodes {
            store.ensure_node(id)?;
        }
        // Nothing is known about the nodes from when the last run stopped until now.
        let stopped = store.last_command_ts()?.unwrap_or(now).min(now);
        let mut nodes = Vec::new();
        for row in store.nodes()? {
            // Skip nodes that were expected in an earlier run but aren't any more.
            if config.nodes.contains(&row.id) {
                nodes.push(load_node(
                    &store,
                    row.id,
                    row.first_seen,
                    row.last_seen,
                    stopped,
                )?);
            }
        }
        let poller = Self {
            config,
            store,
            shared,
            connect,
            clock,
            link: None,
            gateway: GatewayView::default(),
            nodes,
            last_tick: now,
            next_connect: now,
            next_poll: now,
            next_discover: now,
            next_prune: now,
        };
        poller.publish();
        Ok(poller)
    }

    /// Polls until every sender for `requests` is dropped.
    pub fn run(mut self, requests: Receiver<Request>) {
        loop {
            self.tick();
            // A dropped receiver only means the browser stopped waiting for the answer.
            match requests.recv_timeout(MAX_WAIT) {
                Ok(Request::Ping { node_id, reply }) => drop(reply.send(self.ping(node_id))),
                Ok(Request::Scan { reply }) => drop(reply.send(self.scan())),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Does everything that is due. Call it at least every few seconds.
    pub fn tick(&mut self) {
        let now = self.now();
        self.check_clock(now);

        if now >= self.next_prune {
            self.next_prune = now + PRUNE_MS;
            log_error("delete old history", self.store.prune(now - KEEP_MS));
        }
        if self.link.is_none() && now >= self.next_connect {
            self.open_gateway(now);
        }
        if self.link.is_some() {
            self.poll_due(now);
        }
        self.publish();
    }

    /// Pings a node now.
    pub fn ping(&mut self, node_id: u8) -> Result<CommandRecord, String> {
        let index = self
            .nodes
            .iter()
            .position(|node| node.view.id == node_id)
            .ok_or_else(|| format!("there is no node {node_id}"))?;
        let record = self
            .ping_and_read(index)
            .ok_or_else(|| self.not_connected())?;
        self.publish();
        Ok(record)
    }

    /// Looks for every node that isn't online now.
    pub fn scan(&mut self) -> Result<ScanResult, String> {
        for index in 0..self.nodes.len() {
            if self.nodes[index].tracker.status() != Status::Online {
                self.ping_and_read(index);
            }
        }
        self.publish();
        if self.link.is_none() {
            return Err(self.not_connected());
        }
        Ok(self
            .shared
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .counts())
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn not_connected(&self) -> String {
        match &self.gateway.error {
            Some(error) => format!("The gateway isn't connected: {error}"),
            None => "The gateway isn't connected yet".to_owned(),
        }
    }

    /// Handles jumps in the clock since the last tick.
    fn check_clock(&mut self, now: i64) {
        let last = std::mem::replace(&mut self.last_tick, now);
        if now < last {
            // The clock was set back. Without this, nothing would be due until it caught
            // up with the old times.
            self.next_connect = now;
            self.next_poll = now;
            self.next_prune = now;
            self.next_discover = self.next_discover.min(now + self.config.discover_ms);
            for node in &mut self.nodes {
                node.check_due = node.check_due.map(|_| now);
            }
        } else if now - last > (3 * self.config.poll_ms).max(90_000) {
            // The computer was asleep, so nobody was checking the nodes.
            self.all_unknown(last);
        }
    }

    fn open_gateway(&mut self, now: i64) {
        match (self.connect)() {
            Ok(Connection { link, name }) => {
                self.link = Some(link);
                self.gateway = GatewayView {
                    connected: true,
                    name: Some(name),
                    error: None,
                };
                self.next_poll = now;
            }
            Err(error) => {
                self.next_connect = now + RECONNECT_MS;
                self.gateway = GatewayView {
                    connected: false,
                    name: None,
                    error: Some(error),
                };
            }
        }
    }

    fn poll_due(&mut self, now: i64) {
        for index in 0..self.nodes.len() {
            if self.nodes[index].check_due.is_some_and(|due| now >= due) {
                self.ping_and_read(index);
            }
        }
        if now >= self.next_poll {
            self.next_poll = now + self.config.poll_ms;
            for index in 0..self.nodes.len() {
                let node = &self.nodes[index];
                if node.tracker.status() == Status::Online {
                    self.read_sensors(index);
                } else if node.view.found {
                    self.ping_and_read(index);
                }
            }
        }
        if now >= self.next_discover {
            self.next_discover = now + self.config.discover_ms;
            for index in 0..self.nodes.len() {
                if !self.nodes[index].view.found {
                    self.ping_and_read(index);
                }
            }
        }
    }

    /// Pings a node, and reads its sensors if that brought it online. Returns `None` if
    /// the gateway isn't connected.
    fn ping_and_read(&mut self, index: usize) -> Option<CommandRecord> {
        let outcome = self.send(index, Command::Ping, None)?;
        if outcome.came_online {
            self.read_sensors(index);
        }
        Some(outcome.record)
    }

    /// Asks an online node for every reading it supports.
    fn read_sensors(&mut self, index: usize) {
        let mut asked = false;
        for sensor in self.config.sensors {
            if self.nodes[index].refused.contains(&sensor.command) {
                continue;
            }
            asked = true;
            self.send(index, sensor.command, Some(sensor));
            let node = &self.nodes[index];
            // Don't wait for the radio to give up on every sensor of a node that's gone.
            if node.tracker.status() != Status::Online || node.tracker.needs_check() {
                return;
            }
        }
        if !asked {
            // No sensor to ask, but the node still has to show it is alive.
            self.send(index, Command::Ping, None);
        }
    }

    /// Sends one command and records everything the reply says. Returns `None` if the
    /// gateway isn't connected.
    fn send(&mut self, index: usize, command: Command, sensor: Option<&Sensor>) -> Option<Outcome> {
        let id = self.nodes[index].view.id;
        let started = Instant::now();
        let result = self.link.as_mut()?.request(command, id, &[]);
        let latency_ms = started.elapsed().as_millis() as i64;
        let now = self.now();

        let (outcome, reason) = match &result {
            Ok(payload) => {
                let problem =
                    sensor.and_then(|sensor| self.save_reading(index, sensor, payload, now));
                ("ACK", problem)
            }
            Err(ClientError::Nack(reason)) => ("NACK", Some(reason.to_string())),
            Err(err) => ("ERROR", Some(err.to_string())),
        };
        let record = CommandRecord {
            ts: now,
            command: format!("{command:?}"),
            outcome: outcome.to_owned(),
            reason,
            latency_ms,
        };
        log_error("save the command log", self.store.log_command(id, &record));

        let node = &mut self.nodes[index];
        node.view.last_reply = Some(record.clone());
        if matches!(
            result,
            Err(ClientError::Nack(
                NackReason::Unsupported | NackReason::UnknownCommand
            ))
        ) {
            node.refused.push(command);
        }

        let evidence = evidence(&result);
        if evidence == Evidence::GatewayLost {
            // Replies carry no request id. After a timeout, a late reply would be taken
            // for the answer to the next request, so start again with a new connection.
            self.link = None;
            self.next_connect = now + RECONNECT_MS;
            self.gateway = GatewayView {
                connected: false,
                name: None,
                error: record.reason.clone(),
            };
            self.all_unknown(now);
            return Some(Outcome {
                record,
                came_online: false,
            });
        }
        let came_online = self.observe(index, evidence, now);
        Some(Outcome {
            record,
            came_online,
        })
    }

    /// Updates a node's status. Returns `true` if it came online.
    fn observe(&mut self, index: usize, evidence: Evidence, now: i64) -> bool {
        let node = &mut self.nodes[index];
        let id = node.view.id;
        let changed = node.tracker.observe(evidence, now);
        node.check_due = node.tracker.needs_check().then_some(now + CHECK_MS);
        match evidence {
            Evidence::Alive => {
                node.view.found = true;
                node.view.not_configured = false;
                node.view.last_seen = Some(now);
                log_error("save when a node was seen", self.store.mark_seen(id, now));
            }
            Evidence::NotConfigured => node.view.not_configured = true,
            Evidence::Silent => node.view.not_configured = false,
            Evidence::GatewayLost | Evidence::Inconclusive => {}
        }
        // A node that has never been found has no history to add to.
        if changed && node.view.found {
            log_error(
                "save a status change",
                self.store
                    .add_status(id, node.tracker.since(), node.tracker.status()),
            );
        }
        let came_online = changed && node.tracker.status() == Status::Online;
        if came_online {
            // It may have been reflashed with new firmware or sensors.
            node.refused.clear();
        }
        came_online
    }

    /// Nothing is known about any node from `since` on.
    fn all_unknown(&mut self, since: i64) {
        for index in 0..self.nodes.len() {
            self.observe(index, Evidence::GatewayLost, since);
        }
    }

    /// Stores a sensor's reply. Returns what was wrong with it, if anything.
    fn save_reading(
        &mut self,
        index: usize,
        sensor: &Sensor,
        payload: &[u8],
        now: i64,
    ) -> Option<String> {
        let node = &mut self.nodes[index].view;
        node.faults.retain(|name| *name != sensor.name);
        match (sensor.decode)(payload) {
            Decoded::Reading(values) => {
                for (metric, value) in sensor.metrics.iter().zip(values) {
                    node.readings
                        .insert(metric.key.to_owned(), Reading { ts: now, value });
                    log_error(
                        "save a reading",
                        self.store.add_sample(node.id, metric.key, now, value),
                    );
                }
                None
            }
            Decoded::Fault => {
                node.faults.push(sensor.name);
                Some("sensor fault".to_owned())
            }
            Decoded::Malformed => {
                node.faults.push(sensor.name);
                Some(format!("unexpected reply of {} bytes", payload.len()))
            }
        }
    }

    /// Copies the current state to where the web server reads it.
    fn publish(&self) {
        let nodes = self
            .nodes
            .iter()
            .map(|node| NodeView {
                status: node.tracker.status(),
                since: node.view.found.then_some(node.tracker.since()),
                ..node.view.clone()
            })
            .collect();
        let view = View {
            gateway: self.gateway.clone(),
            nodes,
        };
        *self.shared.write().unwrap_or_else(PoisonError::into_inner) = view;
    }
}

impl View {
    pub fn counts(&self) -> ScanResult {
        ScanResult {
            found: self.nodes.iter().filter(|node| node.found).count(),
            expected: self.nodes.len(),
            online: self
                .nodes
                .iter()
                .filter(|node| node.status == Status::Online)
                .count(),
        }
    }
}

/// Rebuilds a node from the database. Its status is unknown from `stopped`, when the last
/// run ended.
fn load_node(
    store: &Store,
    id: u8,
    first_seen: Option<i64>,
    last_seen: Option<i64>,
    stopped: i64,
) -> super::store::Result<Node> {
    let found = first_seen.is_some();
    let since = match store.last_status(id)? {
        Some((ts, Status::Unknown)) => ts,
        _ => {
            if found {
                store.add_status(id, stopped, Status::Unknown)?;
            }
            stopped
        }
    };
    let readings = store
        .latest_samples(id)?
        .into_iter()
        .map(|(metric, ts, value)| (metric, Reading { ts, value }))
        .collect();
    Ok(Node {
        view: NodeView {
            id,
            status: Status::Unknown,
            since: None,
            found,
            not_configured: false,
            last_seen,
            last_reply: store.commands(id, 1)?.pop(),
            readings,
            faults: Vec::new(),
        },
        tracker: Tracker::new(Status::Unknown, since),
        check_due: None,
        refused: Vec::new(),
    })
}

/// Reports a database error and carries on: losing one row is better than not polling.
fn log_error<E: Display>(action: &str, result: Result<(), E>) {
    if let Err(err) = result {
        eprintln!("Could not {action}: {err}");
    }
}

#[cfg(test)]
mod tests;
