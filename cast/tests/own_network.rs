//! Reconnects that fail because our own network is down keep their spacing,
//! at most 5 s, and the first other outcome starts it over at 1 s (C81).

use std::io;
use std::time::{Duration, Instant};

use audiosync_cast::error::{Backoff, ConnectError, ReconnectPacer};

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

// covers: C80
#[test]
fn start_retries_on_our_own_network_keep_the_spacing_and_the_next_failure_starts_over() {
    let mut backoff = Backoff::new();
    let waits: Vec<Duration> = (0..4).map(|_| backoff.next_wait()).collect();
    assert_eq!(waits, [1, 2, 4, 8].map(|s| s * SECOND).to_vec());
    for _ in 0..20 {
        assert_eq!(backoff.own_network_wait(), 5 * SECOND);
    }
    assert_eq!(backoff.next_wait(), SECOND);
    assert_eq!(backoff.next_wait(), 2 * SECOND);

    let mut fresh = Backoff::new();
    assert_eq!(fresh.own_network_wait(), SECOND);
}
