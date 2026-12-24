use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use super::*;
use crate::monitor::sensors::{Decoded, SENSORS};

fn gateway() -> (SimulatedGateway, Arc<AtomicI64>) {
    let time = Arc::new(AtomicI64::new(0));
    let clock = time.clone();
    (
        SimulatedGateway::new(Arc::new(move || clock.load(Ordering::SeqCst))),
        time,
    )
}

#[test]
fn node_1_sends_readings_the_dashboard_can_decode() {
    let (mut gateway, _) = gateway();
    for sensor in SENSORS {
        let payload = gateway.request(sensor.command, 1, &[]).unwrap();
        assert!(
            matches!((sensor.decode)(&payload), Decoded::Reading(_)),
            "{}",
            sensor.name
        );
    }
}

#[test]
fn node_2_appears_after_a_minute() {
    let (mut gateway, time) = gateway();
    assert!(gateway.request(Command::Ping, 2, &[]).is_err());
    time.store(61_000, Ordering::SeqCst);
    assert!(gateway.request(Command::Ping, 2, &[]).is_ok());
}

#[test]
fn node_1_drops_out_and_returns() {
    let (mut gateway, time) = gateway();
    time.store(150_000, Ordering::SeqCst);
    assert!(gateway.request(Command::Ping, 1, &[]).is_err());
    time.store(250_000, Ordering::SeqCst);
    assert!(gateway.request(Command::Ping, 1, &[]).is_ok());
}
