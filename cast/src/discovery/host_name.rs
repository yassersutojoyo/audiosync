//! Host names the user typed for a device (C18). The device may be at
//! another address by the next connection, so each one looks its name up
//! again.

use std::io;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::worker;

/// How long a session waits for a name before it goes where the last lookup
/// found it.
const LOOKUP_WAIT: Duration = Duration::from_secs(5);
const SLICE: Duration = Duration::from_millis(50);

/// Looks a host name up, IPv4 only; it may block.
pub type Resolver = fn(&str, u16) -> io::Result<SocketAddr>;

/// The live [`Resolver`].
pub fn resolve(host: &str, port: u16) -> io::Result<SocketAddr> {
    (host, port)
        .to_socket_addrs()?
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no IPv4 address"))
}

/// A typed host name, and where the latest lookup found it.
#[derive(Clone, Debug)]
pub struct HostName {
    pub(super) host: String,
    pub(crate) at: SocketAddr,
    pub(super) resolver: Resolver,
}

impl PartialEq for HostName {
    fn eq(&self, other: &HostName) -> bool {
        (&self.host, self.at) == (&other.host, other.at)
    }
}

impl Eq for HostName {}

impl HostName {
    /// Where the name is now; `None` when the lookup fails. It blocks.
    pub(super) fn look_up(&self) -> Option<SocketAddr> {
        (self.resolver)(&self.host, self.at.port()).ok()
    }

    /// [`HostName::look_up`] on a thread of its own, left behind once
    /// `selected` is cleared, so a deselect or a quit never waits for it (C88).
    pub(crate) fn look_up_while(&self, selected: &AtomicBool) -> Option<SocketAddr> {
        let (sender, answer) = mpsc::channel();
        let name = self.clone();
        let look_up = move || {
            let _ = sender.send(name.look_up());
        };
        worker::spawn("cast-lookup", look_up, || {}).ok()?;
        let until = Instant::now() + LOOKUP_WAIT;
        while selected.load(Ordering::SeqCst) && Instant::now() < until {
            match answer.recv_timeout(SLICE) {
                Ok(found) => return found,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
        None
    }

    /// The name is at `at` now, which takes the place of its last address
    /// among `addresses`.
    pub(crate) fn moved(&mut self, at: SocketAddr, addresses: &mut Vec<SocketAddr>) {
        let was = std::mem::replace(&mut self.at, at);
        if was == at {
            return;
        }
        if addresses.contains(&at) {
            addresses.retain(|&known| known != was);
        }
        for known in addresses.iter_mut().filter(|known| **known == was) {
            *known = at;
        }
    }
}
