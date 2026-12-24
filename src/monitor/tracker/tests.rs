use std::io;

use super::*;

fn nack(reason: NackReason) -> Result<Vec<u8>, ClientError> {
    Err(ClientError::Nack(reason))
}

#[test]
fn replies_from_the_node_are_alive() {
    assert_eq!(evidence(&Ok(vec![])), Evidence::Alive);
    for reason in [
        NackReason::Unsupported,
        NackReason::ResponseTooLarge,
        NackReason::MalformedResponse,
    ] {
        assert_eq!(evidence(&nack(reason)), Evidence::Alive, "{reason:?}");
    }
}

#[test]
fn unreachable_is_silent_and_unknown_node_is_not_configured() {
    assert_eq!(
        evidence(&nack(NackReason::NodeUnreachable)),
        Evidence::Silent
    );
    assert_eq!(
        evidence(&nack(NackReason::UnknownNode)),
        Evidence::NotConfigured
    );
}

#[test]
fn reasons_the_gateway_may_send_by_itself_are_inconclusive() {
    for reason in [
        NackReason::UnknownCommand,
        NackReason::MalformedFrame,
        NackReason::Unspecified,
        NackReason::Other(9),
    ] {
        assert_eq!(
            evidence(&nack(reason)),
            Evidence::Inconclusive,
            "{reason:?}"
        );
    }
}

#[test]
fn broken_link_is_gateway_lost() {
    let timeout = ClientError::Io(io::ErrorKind::TimedOut.into());
    assert_eq!(evidence(&Err(timeout)), Evidence::GatewayLost);
    assert_eq!(
        evidence(&Err(ClientError::UnexpectedReply(3))),
        Evidence::GatewayLost
    );
}

#[test]
fn one_miss_keeps_an_online_node_online_and_asks_for_a_check() {
    let mut tracker = Tracker::new(Status::Online, 100);
    assert!(!tracker.observe(Evidence::Silent, 200));
    assert_eq!((tracker.status(), tracker.since()), (Status::Online, 100));
    assert!(tracker.needs_check());
}

#[test]
fn a_reply_after_one_miss_keeps_the_online_time() {
    let mut tracker = Tracker::new(Status::Online, 100);
    tracker.observe(Evidence::Silent, 200);
    assert!(!tracker.observe(Evidence::Alive, 300));
    assert_eq!((tracker.status(), tracker.since()), (Status::Online, 100));
    assert!(!tracker.needs_check());
}

#[test]
fn two_misses_in_a_row_go_offline() {
    let mut tracker = Tracker::new(Status::Online, 100);
    tracker.observe(Evidence::Silent, 200);
    assert!(tracker.observe(Evidence::Silent, 300));
    assert_eq!((tracker.status(), tracker.since()), (Status::Offline, 300));
    assert!(!tracker.needs_check());
}

#[test]
fn separate_single_misses_do_not_add_up() {
    let mut tracker = Tracker::new(Status::Online, 100);
    tracker.observe(Evidence::Silent, 200);
    tracker.observe(Evidence::Alive, 300);
    assert!(!tracker.observe(Evidence::Silent, 400));
    assert_eq!(tracker.status(), Status::Online);
}

#[test]
fn unknown_node_goes_offline_after_one_miss() {
    let mut tracker = Tracker::new(Status::Unknown, 100);
    assert!(tracker.observe(Evidence::Silent, 200));
    assert_eq!(tracker.status(), Status::Offline);
}

#[test]
fn offline_node_that_answers_is_online_from_now() {
    let mut tracker = Tracker::new(Status::Offline, 100);
    assert!(tracker.observe(Evidence::Alive, 500));
    assert_eq!((tracker.status(), tracker.since()), (Status::Online, 500));
}

#[test]
fn losing_the_gateway_makes_a_node_unknown() {
    let mut tracker = Tracker::new(Status::Online, 100);
    assert!(tracker.observe(Evidence::GatewayLost, 200));
    assert_eq!(tracker.status(), Status::Unknown);
}

#[test]
fn inconclusive_evidence_changes_nothing() {
    for status in [Status::Online, Status::Offline, Status::Unknown] {
        let mut tracker = Tracker::new(status, 100);
        assert!(!tracker.observe(Evidence::Inconclusive, 200));
        assert_eq!((tracker.status(), tracker.since()), (status, 100));
    }
}
