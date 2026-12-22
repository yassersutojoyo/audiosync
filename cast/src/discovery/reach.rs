//! Whether a device added by address answers (C18). No record vouches for
//! such a device, so a TLS handshake with its address decides whether the
//! list shows it online. Each check runs on a thread of its own and
//! [`Reachability::poll`] only drains their results, so it never blocks.

use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::host_name::HostName;
use super::{DeviceKey, DeviceList, ListEvent};
use crate::client::{PeekedTcp, tls_connector};
use crate::worker;

/// How long a finished check waits for the next one.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// How long a check waits for the device to accept the connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a check gives the whole handshake after the connection.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);

/// Tries to reach `address`; it may block up to its own timeout.
pub type Probe = fn(SocketAddr) -> bool;

/// The live check: the device completes a TLS handshake (C20, C21), and the
/// connection is closed again at once. A TCP accept alone may come from a
/// proxy or filter on the path with no device behind it.
pub fn connects(address: SocketAddr) -> bool {
    let Ok(tcp) = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) else {
        return false;
    };
    let Ok(connector) = tls_connector() else {
        return false;
    };
    let tcp = PeekedTcp::new(tcp).until(Instant::now() + HANDSHAKE_TIMEOUT);
    connector.connect(&address.ip().to_string(), tcp).is_ok()
}

/// A finished check: the address, where its host name is now, whether it
/// was reached, and the device's session changes when it started.
type Found = (SocketAddr, Option<SocketAddr>, bool, u64);

struct Check {
    address: SocketAddr,
    running: bool,
    due: Instant,
    /// The device's session changes as this check last saw them.
    session_changes: u64,
}

/// Checks every device added by address that no session holds: at once,
/// then every [`CHECK_INTERVAL`], and at once again after a session on it.
/// A check that started before the latest session opened or closed is
/// dropped, since it says nothing about the device now.
pub struct Reachability {
    probe: Probe,
    checks: Vec<Check>,
    results: (mpsc::Sender<Found>, mpsc::Receiver<Found>),
}

impl Default for Reachability {
    fn default() -> Reachability {
        Reachability::new(connects)
    }
}

impl Reachability {
    pub fn new(probe: Probe) -> Reachability {
        Reachability {
            probe,
            checks: Vec::new(),
            results: mpsc::channel(),
        }
    }

    /// Takes in finished checks, then starts the ones due. Returns what
    /// changed in `list`.
    pub fn poll(&mut self, list: &mut DeviceList, now: Instant) -> Vec<ListEvent> {
        let mut events = Vec::new();
        while let Ok((address, named, reached, started_under)) = self.results.1.try_recv() {
            let stale = started_under != list.session_changes(address);
            if let Some(check) = self.checks.iter_mut().find(|c| c.address == address) {
                check.running = false;
                check.due = if stale { now } else { now + CHECK_INTERVAL };
            }
            if !stale {
                if let Some(at) = named {
                    list.looked_up(address, at);
                }
                events.extend(list.set_reachable(address, reached));
            }
        }
        let manual: Vec<SocketAddr> = list
            .entries()
            .iter()
            .filter_map(|entry| match entry.key {
                DeviceKey::Manual(address) if !entry.in_session => Some(address),
                _ => None,
            })
            .collect();
        // A running check stays until its result is in, so one address
        // never has two at once.
        self.checks
            .retain(|check| check.running || manual.contains(&check.address));
        for address in manual {
            let session_changes = list.session_changes(address);
            let index = match self.checks.iter().position(|c| c.address == address) {
                Some(index) => index,
                None => {
                    self.checks.push(Check {
                        address,
                        running: false,
                        due: now,
                        session_changes,
                    });
                    self.checks.len() - 1
                }
            };
            let check = &mut self.checks[index];
            if check.session_changes != session_changes {
                check.session_changes = session_changes;
                check.due = now;
            }
            if check.running || check.due > now {
                continue;
            }
            let sender = self.results.0.clone();
            let failed = self.results.0.clone();
            let probe = self.probe;
            let mut places = (list.get(DeviceKey::Manual(address)))
                .map_or_else(Vec::new, |entry| entry.addresses.clone());
            let name = list.names.get(&address).cloned();
            let spawned = worker::spawn(
                "cast-reach",
                move || {
                    let named = name.as_ref().and_then(HostName::look_up);
                    if let (Some(mut name), Some(at)) = (name, named) {
                        name.moved(at, &mut places);
                    }
                    let reached = places.into_iter().any(probe);
                    let _ = sender.send((address, named, reached, session_changes));
                },
                move || {
                    let _ = failed.send((address, None, false, session_changes));
                },
            );
            match spawned {
                Ok(_) => check.running = true,
                Err(_) => check.due = now + CHECK_INTERVAL,
            }
        }
        events
    }
}
