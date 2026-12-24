//! The SQLite database: readings, status changes, the command log and node labels.
//!
//! All times are UTC milliseconds from the host's clock.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::CommandRecord;
use super::tracker::Status;

/// One row per metric and reading, so a new sensor needs no schema change.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS nodes (
    id INTEGER PRIMARY KEY,
    label TEXT NOT NULL DEFAULT '',
    first_seen INTEGER,
    last_seen INTEGER
);
CREATE TABLE IF NOT EXISTS samples (
    node_id INTEGER NOT NULL,
    metric TEXT NOT NULL,
    ts INTEGER NOT NULL,
    value REAL NOT NULL,
    PRIMARY KEY (node_id, metric, ts)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS status_events (
    id INTEGER PRIMARY KEY,
    node_id INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    status TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS status_events_by_node ON status_events (node_id, ts);
CREATE TABLE IF NOT EXISTS command_log (
    id INTEGER PRIMARY KEY,
    node_id INTEGER NOT NULL,
    ts INTEGER NOT NULL,
    command TEXT NOT NULL,
    outcome TEXT NOT NULL,
    reason TEXT,
    latency_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS command_log_by_node ON command_log (node_id, ts);
";

pub type Result<T> = rusqlite::Result<T>;

#[derive(Debug, Clone, PartialEq)]
pub struct NodeRow {
    pub id: u8,
    /// Empty if the user hasn't set one.
    pub label: String,
    /// When the node first answered. `None` if it never has.
    pub first_seen: Option<i64>,
    pub last_seen: Option<i64>,
}

/// How detailed a history series is.
#[derive(Debug, Clone, Copy)]
pub enum Resolution {
    /// Every sample. Samples more than `gap_ms` apart have a null point between them.
    Raw { gap_ms: i64 },
    /// The average of each period of this many milliseconds. Empty periods are null.
    Bucket(i64),
}

/// A point on a chart. `v` is `None` where there is no data, so the line breaks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    pub t: i64,
    pub v: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub avg: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Series {
    pub points: Vec<Point>,
    /// From every sample in the range, not from the averaged points.
    pub stats: Option<Stats>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    pub status: Status,
    pub from: i64,
    pub to: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Timeline {
    pub segments: Vec<Segment>,
    /// Online time as a share of the time the node could be checked.
    pub online_percent: Option<f64>,
}

impl ToSql for Status {
    fn to_sql(&self, target: Assign) -> Result<()> {
        let text = match self {
            Status::Online => "online",
            Status::Offline => "offline",
            Status::Unknown => "unknown",
        };
        text.to_sql(target)
    }
}

impl FromSql for Status {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "online" => Ok(Status::Online),
            "offline" => Ok(Status::Offline),
            "unknown" => Ok(Status::Unknown),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

/// The database. Share it between threads with an `Arc`.
pub struct Store {
    connection: Mutex<Connection>,
}

impl Store {
    /// Opens the database file, creating it and its folder if needed.
    pub fn open(path: &Path) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        if let Some(folder) = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
        {
            std::fs::create_dir_all(folder)?;
        }
        Ok(Self::from_connection(Connection::open(path)?)?)
    }

    /// A database that disappears when dropped, for tests.
    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(connection: Connection) -> Result<Self> {
        // WAL with NORMAL sync avoids a disk flush on every insert. A power cut can lose
        // the last few readings but can't corrupt the file.
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.execute_batch(SCHEMA)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // A panic elsewhere can't leave the connection half-updated: SQLite rolls back.
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a node if it isn't already there.
    pub fn ensure_node(&self, id: u8) -> Result<()> {
        self.db()
            .execute("INSERT OR IGNORE INTO nodes (id) VALUES (?1)", [id])?;
        Ok(())
    }

    pub fn nodes(&self) -> Result<Vec<NodeRow>> {
        self.db()
            .prepare_cached("SELECT id, label, first_seen, last_seen FROM nodes ORDER BY id")?
            .query_map([], |row| {
                Ok(NodeRow {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    first_seen: row.get(2)?,
                    last_seen: row.get(3)?,
                })
            })?
            .collect()
    }

    /// Returns `false` if there is no such node.
    pub fn set_label(&self, id: u8, label: &str) -> Result<bool> {
        let changed = self.db().execute(
            "UPDATE nodes SET label = ?2 WHERE id = ?1",
            params![id, label],
        )?;
        Ok(changed > 0)
    }

    /// Records that a node answered at `ts`.
    pub fn mark_seen(&self, id: u8, ts: i64) -> Result<()> {
        self.db().execute(
            "UPDATE nodes SET first_seen = COALESCE(first_seen, ?2), last_seen = ?2 WHERE id = ?1",
            params![id, ts],
        )?;
        Ok(())
    }

    pub fn add_sample(&self, id: u8, metric: &str, ts: i64, value: f64) -> Result<()> {
        self.db()
            .prepare_cached("INSERT OR REPLACE INTO samples VALUES (?1, ?2, ?3, ?4)")?
            .execute(params![id, metric, ts, value])?;
        Ok(())
    }

    /// The newest `(metric, time, value)` of each metric.
    pub fn latest_samples(&self, id: u8) -> Result<Vec<(String, i64, f64)>> {
        // SQLite fills `value` from the row that has MAX(ts).
        self.db()
            .prepare_cached(
                "SELECT metric, MAX(ts), value FROM samples WHERE node_id = ?1 GROUP BY metric",
            )?
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect()
    }

    /// Records that a node's status changed at `ts`.
    pub fn add_status(&self, id: u8, ts: i64, status: Status) -> Result<()> {
        self.db().execute(
            "INSERT INTO status_events (node_id, ts, status) VALUES (?1, ?2, ?3)",
            params![id, ts, status],
        )?;
        Ok(())
    }

    pub fn last_status(&self, id: u8) -> Result<Option<(i64, Status)>> {
        self.db()
            .query_row(
                "SELECT ts, status FROM status_events WHERE node_id = ?1
                 ORDER BY ts DESC, id DESC LIMIT 1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }

    pub fn log_command(&self, id: u8, record: &CommandRecord) -> Result<()> {
        self.db()
            .prepare_cached(
                "INSERT INTO command_log (node_id, ts, command, outcome, reason, latency_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                id,
                record.ts,
                record.command,
                record.outcome,
                record.reason,
                record.latency_ms
            ])?;
        Ok(())
    }

    /// The newest `limit` commands sent to a node, newest first.
    pub fn commands(&self, id: u8, limit: u32) -> Result<Vec<CommandRecord>> {
        self.db()
            .prepare_cached(
                "SELECT ts, command, outcome, reason, latency_ms FROM command_log
                 WHERE node_id = ?1 ORDER BY ts DESC, id DESC LIMIT ?2",
            )?
            .query_map(params![id, limit], |row| {
                Ok(CommandRecord {
                    ts: row.get(0)?,
                    command: row.get(1)?,
                    outcome: row.get(2)?,
                    reason: row.get(3)?,
                    latency_ms: row.get(4)?,
                })
            })?
            .collect()
    }

    /// When any node was last sent a command.
    pub fn last_command_ts(&self) -> Result<Option<i64>> {
        self.db()
            .query_row("SELECT MAX(ts) FROM command_log", [], |row| row.get(0))
    }

    /// One metric's samples from `from` up to but not including `to`.
    pub fn history(
        &self,
        id: u8,
        metric: &str,
        from: i64,
        to: i64,
        resolution: Resolution,
    ) -> Result<Series> {
        let samples: Vec<(i64, f64)> = self
            .db()
            .prepare_cached(
                "SELECT ts, value FROM samples
                 WHERE node_id = ?1 AND metric = ?2 AND ts >= ?3 AND ts < ?4 ORDER BY ts",
            )?
            .query_map(params![id, metric, from, to], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<_>>()?;

        let points = match resolution {
            _ if samples.is_empty() => Vec::new(),
            Resolution::Raw { gap_ms } => raw_points(&samples, gap_ms),
            Resolution::Bucket(width) => bucket_points(&samples, from, to, width),
        };
        Ok(Series {
            points,
            stats: stats(&samples),
        })
    }

    /// A node's status changes between `from` and `to`. Starts later than `from` if
    /// nothing is recorded before then.
    pub fn timeline(&self, id: u8, from: i64, to: i64) -> Result<Timeline> {
        let events: Vec<(i64, Status)> = self
            .db()
            .prepare_cached(
                "SELECT ts, status FROM status_events WHERE node_id = ?1 AND ts < ?2
                 ORDER BY ts, id",
            )?
            .query_map(params![id, to], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_>>()?;

        let mut segments = Vec::new();
        for (index, &(start, status)) in events.iter().enumerate() {
            let end = events.get(index + 1).map_or(to, |next| next.0);
            let start = start.max(from);
            if end > start {
                segments.push(Segment {
                    status,
                    from: start,
                    to: end,
                });
            }
        }

        let total = |wanted: Status| -> i64 {
            segments
                .iter()
                .filter(|segment| segment.status == wanted)
                .map(|segment| segment.to - segment.from)
                .sum()
        };
        let online = total(Status::Online);
        let checked = online + total(Status::Offline);
        let online_percent = (checked > 0).then(|| 100.0 * online as f64 / checked as f64);
        Ok(Timeline {
            segments,
            online_percent,
        })
    }

    /// Deletes history from before `cutoff`. Keeps nodes and their labels, and each node's
    /// last status before `cutoff`, because that is its status at the start of the range.
    pub fn prune(&self, cutoff: i64) -> Result<()> {
        let mut db = self.db();
        let transaction = db.transaction()?;
        transaction.execute("DELETE FROM samples WHERE ts < ?1", [cutoff])?;
        transaction.execute("DELETE FROM command_log WHERE ts < ?1", [cutoff])?;
        transaction.execute(
            "DELETE FROM status_events WHERE ts < ?1 AND id <> (
                 SELECT latest.id FROM status_events AS latest
                 WHERE latest.node_id = status_events.node_id AND latest.ts < ?1
                 ORDER BY latest.ts DESC, latest.id DESC LIMIT 1
             )",
            [cutoff],
        )?;
        transaction.commit()
    }
}

fn raw_points(samples: &[(i64, f64)], gap_ms: i64) -> Vec<Point> {
    let mut points = Vec::with_capacity(samples.len());
    let mut previous: Option<i64> = None;
    for &(t, value) in samples {
        if let Some(previous) = previous.filter(|previous| t - previous > gap_ms) {
            points.push(Point {
                t: previous + 1,
                v: None,
            });
        }
        points.push(Point { t, v: Some(value) });
        previous = Some(t);
    }
    points
}

/// Averages `samples` over periods of `width`. Each point is at the middle of its period.
fn bucket_points(samples: &[(i64, f64)], from: i64, to: i64, width: i64) -> Vec<Point> {
    let mut samples = samples.iter().peekable();
    let mut points = Vec::new();
    let mut start = from;
    while start < to {
        let end = start + width;
        let (mut sum, mut count) = (0.0, 0u32);
        while let Some((_, value)) = samples.next_if(|(ts, _)| *ts < end) {
            sum += value;
            count += 1;
        }
        let average = (count > 0).then(|| sum / f64::from(count));
        points.push(Point {
            t: start + width / 2,
            v: average,
        });
        start = end;
    }
    points
}

fn stats(samples: &[(i64, f64)]) -> Option<Stats> {
    let &(_, first) = samples.first()?;
    let (mut min, mut max, mut sum) = (first, first, 0.0);
    for &(_, value) in samples {
        min = min.min(value);
        max = max.max(value);
        sum += value;
    }
    Some(Stats {
        min,
        max,
        avg: sum / samples.len() as f64,
    })
}

#[cfg(test)]
mod tests;
