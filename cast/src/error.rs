//! The sender's typed errors and end reasons (C80, C83).

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::framing::FrameError;

/// Why a connection attempt failed (C80). Each says its cause.
#[derive(Debug)]
pub enum ConnectError {
    /// No address to try.
    NoAddress,
    /// No TCP connection to any address; the last error.
    Tcp {
        address: SocketAddr,
        error: io::Error,
    },
    /// The TLS handshake failed, with what the TLS stack reported, which
    /// names the alert when there was one (C20).
    Tls {
        address: SocketAddr,
        message: String,
    },
    /// No `RECEIVER_STATUS` in time after `CONNECT` (C33).
    NoStatus,
    /// The channel ended before it was ready.
    Ended(EndReason),
    /// A device with a pinned key declined or did not answer the challenge
    /// (C129); retried as any connect failure. Holds the C132 line.
    Unauthenticated(String),
    /// Another device answers at the address by now, or the device has a new
    /// key where nothing tells the two apart (C129); retried as any connect
    /// failure. Holds the C132 line.
    AnotherDevice(String),
    /// The device's TLS certificate is outside its dates by this host's
    /// clock (C124); retried as any connect failure. Holds the C132 line.
    Clock(String),
    /// The device's answer failed its checks (C130); never retried. Holds
    /// the C132 line.
    Refused(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectError::NoAddress => f.write_str("the device has no address"),
            ConnectError::Tcp { address, error } => {
                write!(f, "no connection to {address}: {error}")
            }
            ConnectError::Tls { address, message } => {
                write!(f, "TLS handshake with {address} failed: {message}")
            }
            ConnectError::NoStatus => f.write_str("the device did not report its status"),
            ConnectError::Ended(reason) => write!(f, "the connection ended: {reason}"),
            ConnectError::Unauthenticated(line)
            | ConnectError::AnotherDevice(line)
            | ConnectError::Clock(line)
            | ConnectError::Refused(line) => f.write_str(line),
        }
    }
}

impl std::error::Error for ConnectError {}

impl ConnectError {
    /// No TCP connection because our own network is down, has no route or
    /// lost the local address (C81).
    pub fn own_network(&self) -> bool {
        matches!(
            self,
            ConnectError::Tcp { error, .. } if matches!(
                error.kind(),
                io::ErrorKind::NetworkDown
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::AddrNotAvailable
            )
        )
    }
}

/// Why a launch of the Default Media Receiver failed (C41, C83).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    /// The channel is not ready for a launch (C33).
    NotReady,
    /// `LAUNCH_ERROR` or another error reply, with its `reason`.
    Refused { reason: String },
    /// No status listing the app in time.
    Timeout,
    /// The channel ended during the launch.
    Ended(EndReason),
    /// Not launched after an outage while the host was Quiet, so the
    /// speaker waits for sound (C80, C141).
    Quiet,
    /// A start nobody asked for found the device in use and left it alone
    /// (C150), or somebody took it over from our session (C43); what its
    /// status said, for the log.
    InUse(String),
    /// As [`LaunchError::InUse`], for a device in standby.
    Standby(String),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::NotReady => f.write_str("the device is not ready"),
            LaunchError::Refused { reason } => {
                write!(f, "the device refused to start the media player ({reason})")
            }
            LaunchError::Timeout => f.write_str("the media player did not start in time"),
            LaunchError::Ended(reason) => write!(f, "the connection ended: {reason}"),
            LaunchError::Quiet => f.write_str("not launched again while nothing plays"),
            LaunchError::InUse(said) => write!(f, "the device is in use ({said})"),
            LaunchError::Standby(said) => write!(f, "the device is in standby ({said})"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Why a channel ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// No `RECEIVER_STATUS` after the first `GET_STATUS` (C33).
    NoStatus,
    /// The app was stopped or replaced elsewhere (C43).
    TakenOver,
    /// Nothing arrived for the dead-channel time (C36).
    Silent,
    /// The device sent `CLOSE` from the platform, or closed the stream.
    ClosedByDevice,
    /// The app's virtual connection closed again after its one reconnect
    /// (C82).
    AppClosed,
    /// A framing or decoding fault (C25).
    Fault(FrameError),
    /// The socket failed.
    Io(String),
    /// The sender's own teardown finished (C87).
    Stopped,
}

impl fmt::Display for EndReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndReason::NoStatus => f.write_str("the device did not report its status"),
            EndReason::TakenOver => f.write_str("taken over"),
            EndReason::Silent => f.write_str("the device stopped answering"),
            EndReason::ClosedByDevice => f.write_str("the device closed the connection"),
            EndReason::AppClosed => f.write_str("the media player closed its connection"),
            EndReason::Fault(fault) => write!(f, "protocol fault: {fault}"),
            EndReason::Io(error) => write!(f, "connection error: {error}"),
            EndReason::Stopped => f.write_str("stopped"),
        }
    }
}

/// The wait before each connect retry (C80): 1 s, doubling up to 30 s.
#[derive(Clone, Debug)]
pub struct Backoff {
    next: Duration,
    /// As [`ReconnectPacer`]'s.
    own_network: bool,
}

impl Backoff {
    pub const FIRST: Duration = Duration::from_secs(1);
    pub const MAX: Duration = Duration::from_secs(30);

    pub fn new() -> Backoff {
        Backoff {
            next: Self::FIRST,
            own_network: false,
        }
    }

    /// The wait before the next attempt; each call doubles the one after.
    pub fn next_wait(&mut self) -> Duration {
        if std::mem::take(&mut self.own_network) {
            self.reset();
        }
        let wait = self.next;
        self.next = (self.next * 2).min(Self::MAX);
        wait
    }

    /// The wait after an attempt that failed on our own network (C80): the
    /// last one, at most 5 s.
    pub fn own_network_wait(&mut self) -> Duration {
        self.own_network = true;
        (self.next / 2)
            .max(Self::FIRST)
            .min(ReconnectPacer::OWN_NETWORK)
    }

    /// After a connection that worked.
    pub fn reset(&mut self) {
        self.next = Self::FIRST;
    }
}

impl Default for Backoff {
    fn default() -> Backoff {
        Backoff::new()
    }
}

/// The spacing of reconnects to one receiver across channel deaths (C81):
/// the first at once, then 1, 2, 4 and 8 s, then every 10 s.
#[derive(Clone, Debug, Default)]
pub struct ReconnectPacer {
    attempts: u32,
    connected_at: Option<Instant>,
    /// The last attempt failed on our own network: the next other outcome
    /// starts the spacing over at 1 s.
    own_network: bool,
}

impl ReconnectPacer {
    pub const MAX: Duration = Duration::from_secs(10);
    /// The longest wait after a failure of our own network.
    pub const OWN_NETWORK: Duration = Duration::from_secs(5);
    /// How long a reconnected channel must live to start the spacing over.
    pub const HEALTHY: Duration = Duration::from_secs(60);

    /// The wait before a reconnect attempt that is due at `now`.
    pub fn next_wait(&mut self, now: Instant) -> Duration {
        if self
            .connected_at
            .take()
            .is_some_and(|at| now.saturating_duration_since(at) >= Self::HEALTHY)
        {
            self.attempts = 0;
        }
        if std::mem::take(&mut self.own_network) {
            self.attempts = self.attempts.min(1);
        }
        let wait = match self.attempts {
            0 => Duration::ZERO,
            n => Duration::from_secs(1 << (n - 1).min(4)).min(Self::MAX),
        };
        self.attempts = self.attempts.saturating_add(1);
        wait
    }

    /// The wait after an attempt that failed on our own network (C81): the
    /// spacing doesn't advance, and the wait is at most 5 s.
    pub fn own_network_wait(&mut self) -> Duration {
        self.own_network = true;
        let n = self.attempts.max(1);
        Duration::from_secs(1 << (n - 1).min(4)).min(Self::OWN_NETWORK)
    }

    /// A reconnect at `now` got the session going again.
    pub fn connected(&mut self, now: Instant) {
        self.connected_at = Some(now);
    }

    /// The receiver announced itself again: the next attempt goes at once.
    pub fn announced(&mut self) {
        self.attempts = 0;
    }
}
