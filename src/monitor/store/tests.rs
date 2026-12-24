use super::*;

fn store() -> Store {
    let store = Store::in_memory().unwrap();
    store.ensure_node(1).unwrap();
    store
}

fn record(ts: i64, outcome: &str) -> CommandRecord {
    CommandRecord {
        ts,
        command: "Ping".into(),
        outcome: outcome.into(),
        reason: None,
        latency_ms: 38,
    }
}

fn values(series: &Series) -> Vec<(i64, Option<f64>)> {
    series
        .points
        .iter()
        .map(|point| (point.t, point.v))
        .collect()
}

#[test]
fn label_is_saved_and_survives_ensure_node() {
    let store = store();
    assert!(store.set_label(1, "Bedroom").unwrap());
    store.ensure_node(1).unwrap();
    assert_eq!(store.nodes().unwrap()[0].label, "Bedroom");
}

#[test]
fn label_for_an_unknown_node_is_refused() {
    assert!(!store().set_label(9, "Attic").unwrap());
}

#[test]
fn first_seen_is_kept_and_last_seen_moves() {
    let store = store();
    assert_eq!(store.nodes().unwrap()[0].first_seen, None);
    store.mark_seen(1, 100).unwrap();
    store.mark_seen(1, 200).unwrap();
    let node = &store.nodes().unwrap()[0];
    assert_eq!((node.first_seen, node.last_seen), (Some(100), Some(200)));
}

#[test]
fn raw_history_marks_gaps_with_null() {
    let store = store();
    for (ts, value) in [(1_000, 20.0), (2_000, 21.0), (9_000, 22.0)] {
        store.add_sample(1, "temp_c", ts, value).unwrap();
    }
    let series = store
        .history(1, "temp_c", 0, 10_000, Resolution::Raw { gap_ms: 3_000 })
        .unwrap();
    assert_eq!(
        values(&series),
        [
            (1_000, Some(20.0)),
            (2_000, Some(21.0)),
            (2_001, None),
            (9_000, Some(22.0))
        ]
    );
}

#[test]
fn bucketed_history_averages_and_leaves_empty_buckets_null() {
    let store = store();
    for (ts, value) in [(0, 10.0), (500, 20.0), (2_500, 30.0)] {
        store.add_sample(1, "temp_c", ts, value).unwrap();
    }
    let series = store
        .history(1, "temp_c", 0, 3_000, Resolution::Bucket(1_000))
        .unwrap();
    assert_eq!(
        values(&series),
        [(500, Some(15.0)), (1_500, None), (2_500, Some(30.0))]
    );
}

#[test]
fn stats_come_from_raw_samples_in_range() {
    let store = store();
    for (ts, value) in [(0, 99.0), (1_000, 10.0), (1_100, 10.0), (2_500, 40.0)] {
        store.add_sample(1, "temp_c", ts, value).unwrap();
    }
    let series = store
        .history(1, "temp_c", 1_000, 3_000, Resolution::Bucket(1_000))
        .unwrap();
    // Averaging the two buckets instead would give 25.
    assert_eq!(
        series.stats,
        Some(Stats {
            min: 10.0,
            max: 40.0,
            avg: 20.0
        })
    );
}

#[test]
fn stats_are_none_without_samples() {
    let series = store()
        .history(1, "temp_c", 0, 1_000, Resolution::Raw { gap_ms: 1 })
        .unwrap();
    assert_eq!(series.stats, None);
    assert!(series.points.is_empty());
}

#[test]
fn timeline_starts_with_the_status_before_the_range() {
    let store = store();
    store.add_status(1, 100, Status::Online).unwrap();
    store.add_status(1, 1_500, Status::Offline).unwrap();
    let timeline = store.timeline(1, 1_000, 2_000).unwrap();
    assert_eq!(
        timeline.segments,
        [
            Segment {
                status: Status::Online,
                from: 1_000,
                to: 1_500
            },
            Segment {
                status: Status::Offline,
                from: 1_500,
                to: 2_000
            },
        ]
    );
    assert_eq!(timeline.online_percent, Some(50.0));
}

#[test]
fn unknown_time_is_left_out_of_the_online_percentage() {
    let store = store();
    store.add_status(1, 0, Status::Unknown).unwrap();
    store.add_status(1, 500, Status::Online).unwrap();
    let timeline = store.timeline(1, 0, 1_000).unwrap();
    assert_eq!(timeline.online_percent, Some(100.0));

    let all_unknown = store.timeline(1, 0, 400).unwrap();
    assert_eq!(all_unknown.online_percent, None);
}

#[test]
fn commands_are_newest_first_and_limited() {
    let store = store();
    for ts in [1, 2, 3] {
        store.log_command(1, &record(ts, "ACK")).unwrap();
    }
    let log = store.commands(1, 2).unwrap();
    assert_eq!(log, [record(3, "ACK"), record(2, "ACK")]);
    assert_eq!(store.last_command_ts().unwrap(), Some(3));
}

#[test]
fn latest_samples_has_one_value_per_metric() {
    let store = store();
    store.add_sample(1, "temp_c", 1, 20.0).unwrap();
    store.add_sample(1, "temp_c", 2, 21.0).unwrap();
    store.add_sample(1, "humidity", 1, 50.0).unwrap();
    let mut latest = store.latest_samples(1).unwrap();
    latest.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        latest,
        [
            ("humidity".to_owned(), 1, 50.0),
            ("temp_c".to_owned(), 2, 21.0)
        ]
    );
}

#[test]
fn prune_removes_old_rows_but_keeps_label_and_starting_status() {
    let store = store();
    store.set_label(1, "Bedroom").unwrap();
    for ts in [100, 200, 2_000] {
        store.add_sample(1, "temp_c", ts, 20.0).unwrap();
        store.log_command(1, &record(ts, "ACK")).unwrap();
    }
    store.add_status(1, 100, Status::Offline).unwrap();
    store.add_status(1, 200, Status::Online).unwrap();

    store.prune(1_000).unwrap();

    let series = store
        .history(1, "temp_c", 0, 3_000, Resolution::Raw { gap_ms: 9_000 })
        .unwrap();
    assert_eq!(values(&series), [(2_000, Some(20.0))]);
    assert_eq!(store.commands(1, 10).unwrap().len(), 1);
    assert_eq!(store.nodes().unwrap()[0].label, "Bedroom");
    let timeline = store.timeline(1, 1_000, 2_000).unwrap();
    assert_eq!(
        timeline.segments,
        [Segment {
            status: Status::Online,
            from: 1_000,
            to: 2_000
        }]
    );
    assert_eq!(store.last_status(1).unwrap(), Some((200, Status::Online)));
}

#[test]
fn data_survives_reopening_the_file() {
    let dir = std::env::temp_dir().join(format!("node-orchestrator-test-{}", std::process::id()));
    let path = dir.join("nested/telemetry.db");
    {
        let store = Store::open(&path).unwrap();
        store.ensure_node(1).unwrap();
        store.set_label(1, "Kitchen").unwrap();
    }
    let label = Store::open(&path).unwrap().nodes().unwrap()[0]
        .label
        .clone();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(label, "Kitchen");
}
