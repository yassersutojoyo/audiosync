//! Starts and reconnects that fail because our own network is down keep their
//! spacing, at most 5 s, and the first other outcome starts it over at 1 s
//! (C80, C81).

mod common;

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use audiosync_cast::error::{ConnectError, ReconnectPacer};
use audiosync_cast::session::connect_retrying_with;

const SECOND: Duration = Duration::from_secs(1);

// covers: C81
#[test]
fn own_network_failures_keep_the_spacing_and_the_next_outcome_starts_over() {
    let now = Instant::now();
    let mut pacer = ReconnectPacer::default();
    let waits: Vec<Duration> = (0..5).map(|_| pacer.next_wait(now)).collect();
    assert_eq!(waits, [0, 1, 2, 4, 8].map(|s| s * SECOND).to_vec());
    for _ in 0..20 {
        assert_eq!(pacer.own_network_wait(), 5 * SECOND);
    }
    assert_eq!(pacer.next_wait(now), SECOND);
    assert_eq!(pacer.next_wait(now), 2 * SECOND);

    let mut fresh = ReconnectPacer::default();
    fresh.next_wait(now);
    assert_eq!(fresh.own_network_wait(), SECOND);
}

// covers: C80
#[test]
fn a_start_keeps_its_spacing_while_our_own_network_is_down() {
    let refused = SocketAddr::from(([127, 0, 0, 1], 1));
    let unrouted = common::unrouted_address();
    let mut addresses = [refused, refused, unrouted, unrouted, refused, refused].into_iter();
    let selected = AtomicBool::new(true);
    let mut waits = Vec::new();
    let result = connect_retrying_with(
        || addresses.next().into_iter().collect(),
        &selected,
        None,
        |error, wait| {
            waits.push((error.own_network(), wait));
            selected.store(waits.len() < 6, Ordering::SeqCst);
        },
    );
    assert!(result.is_err());
    let expected = [
        (false, 1),
        (false, 2),
        (true, 2),
        (true, 2),
        (false, 1),
        (false, 2),
    ];
    assert_eq!(waits, expected.map(|(own, s)| (own, s * SECOND)).to_vec());
}

// covers: C81
#[test]
fn a_down_or_unrouted_network_and_a_lost_address_are_our_own_side() {
    let tcp = |kind| ConnectError::Tcp {
        address: "192.0.2.1:8009".parse().expect("address"),
        error: io::Error::from(kind),
    };
    for kind in [
        io::ErrorKind::NetworkDown,
        io::ErrorKind::NetworkUnreachable,
        io::ErrorKind::AddrNotAvailable,
    ] {
        assert!(tcp(kind).own_network(), "{kind:?}");
    }
    for kind in [
        io::ErrorKind::TimedOut,
        io::ErrorKind::HostUnreachable,
        io::ErrorKind::ConnectionRefused,
    ] {
        assert!(!tcp(kind).own_network(), "{kind:?}");
    }
    assert!(!ConnectError::NoStatus.own_network());
}
