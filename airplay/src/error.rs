//! Typed errors and warnings, one set per speaker (P133).
//!
//! An error ends the session it belongs to and nothing else: no other
//! session, and never the audio input. A warning leaves the session running.
//! Nothing here panics.

use std::fmt;
use std::time::Duration;

use crate::rtsp::Method;
use crate::sdp::Codec;

/// Why a receiver can't be driven (P139).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsupportedReason {
    /// No encryption mode the sender supports: `et` lacks 0 and the device
    /// isn't an Apple TV with legacy pairing (P59, P1).
    Encryption,
    /// No codec the sender may use (P74).
    Codec,
    /// No UDP transport (P12, G14).
    Transport,
    /// The OPTIONS answer lacks ANNOUNCE, SETUP or RECORD (P27).
    Methods,
    /// A format other than 44 100 Hz, 16-bit stereo (P16, P72).
    Format,
    /// Only the AirPlay 2 path could serve the device, and it is off (P2).
    AirPlay2Only,
    /// The receiver refused the session SETUP's timing and PTP can't take
    /// its place (P157).
    Timing,
    /// Sixteen AirPlay 2 sessions are running; the speaker waits for a
    /// place (P204).
    TooManyAirPlay2Sessions,
    /// The receiver takes only PTP and has no address in the address family
    /// the PTP service runs in; it waits until the service is free (P205).
    PtpOtherNetwork,
    /// The Apple TV of a home theater group the host plays, or the group of
    /// an Apple TV the host plays by itself (P177).
    PlaysThroughSpeakers,
}

impl fmt::Display for UnsupportedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            UnsupportedReason::Encryption => "encryption",
            UnsupportedReason::Codec => "codec",
            UnsupportedReason::Transport => "transport",
            UnsupportedReason::Methods => "methods",
            UnsupportedReason::Format => "format",
            UnsupportedReason::AirPlay2Only => "AirPlay 2 only",
            UnsupportedReason::Timing => "timing",
            UnsupportedReason::TooManyAirPlay2Sessions => "too many AirPlay 2 speakers",
            UnsupportedReason::PtpOtherNetwork => "PTP in use on another network",
            UnsupportedReason::PlaysThroughSpeakers => "plays through its speakers",
        })
    }
}

/// The kinds of P133.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The TCP connect was refused, unreachable or unanswered for 5 s (P134).
    Unreachable,
    /// A response didn't arrive within 10 s (P134).
    Timeout,
    /// A digest challenge arrived and the host gave no password (P39, P135).
    PasswordRequired,
    /// The receiver rejected the password (P38, P135).
    WrongPassword,
    /// The receiver needs a legacy pairing, or rejected the stored one
    /// (P46, P58).
    PairingRequired,
    /// A pairing step was answered with 470 or another non-200 status, except
    /// a Busy answer (P58, P136).
    PairingFailed,
    /// A 403 to `/pair-pin-start`: the receiver won't show a code to this
    /// sender, so no PIN can follow (P58).
    CodeRefused,
    /// The receiver closed the connection while the sender waited for the PIN
    /// (P51, P136).
    PairingCancelled,
    /// A paired receiver's pair-verify signature didn't check out against
    /// the key it gave at pairing, so it may be another device at its
    /// address. The sender never signs, and the stored credentials stay
    /// (P56, P136).
    ReceiverUnverified,
    /// 453 to ANNOUNCE, SETUP or RECORD, or 409 to any request before RECORD
    /// is answered, pairing and verification included (P137).
    Busy,
    /// Any other failure status to OPTIONS, ANNOUNCE, SETUP or RECORD (P138).
    Refused,
    /// The receiver can't be driven (P139).
    Unsupported(UnsupportedReason),
    /// A malformed or unexpected message (P140).
    ProtocolError,
    /// The connection died or the receiver went silent (P141).
    Lost,
}

impl ErrorKind {
    /// Kinds that need the user, so the host doesn't retry them on its own
    /// (P135, P142).
    pub fn needs_user(self) -> bool {
        matches!(
            self,
            ErrorKind::PasswordRequired
                | ErrorKind::WrongPassword
                | ErrorKind::PairingRequired
                | ErrorKind::PairingFailed
                | ErrorKind::CodeRefused
                | ErrorKind::ReceiverUnverified
                | ErrorKind::Unsupported(_)
        )
    }
}

impl ErrorKind {
    /// What a host tells the user about this kind (P133).
    pub fn user_reason(self) -> UserReason {
        match self {
            ErrorKind::Unreachable | ErrorKind::Timeout => UserReason::NotResponding,
            ErrorKind::PasswordRequired => UserReason::PasswordRequired,
            ErrorKind::WrongPassword => UserReason::WrongPassword,
            ErrorKind::PairingRequired | ErrorKind::PairingFailed | ErrorKind::PairingCancelled => {
                UserReason::PairingRequired
            }
            ErrorKind::CodeRefused => UserReason::CodeRefused,
            ErrorKind::ReceiverUnverified => UserReason::ReceiverUnverified,
            ErrorKind::Busy => UserReason::Busy,
            ErrorKind::Refused => UserReason::Refused,
            ErrorKind::Unsupported(reason) => UserReason::Unsupported(reason),
            ErrorKind::ProtocolError => UserReason::Incompatible,
            ErrorKind::Lost => UserReason::ConnectionLost,
        }
    }
}

/// The few kinds of message a host shows for an error, grouped from the
/// kinds of P133. Whether the user must act is
/// [`ErrorKind::needs_user`]; everything else is retried (P142).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserReason {
    /// The speaker didn't answer: no connection, or no response in time
    /// (Unreachable, Timeout).
    NotResponding,
    /// The speaker needs a password and none was given.
    PasswordRequired,
    /// The speaker rejected the password.
    WrongPassword,
    /// The speaker needs pairing, or rejected or cancelled it.
    PairingRequired,
    /// The speaker won't show a pairing code to this sender.
    CodeRefused,
    /// The speaker didn't prove it is the one that was paired.
    ReceiverUnverified,
    /// Another sender seems to be playing to it.
    Busy,
    /// The speaker turned the session down.
    Refused,
    /// The sender can't drive this speaker, for this reason.
    Unsupported(UnsupportedReason),
    /// The speaker answered in a way the sender doesn't understand.
    Incompatible,
    /// The connection died or the speaker went silent while playing.
    ConnectionLost,
}

/// An error that ended a session, with the request and status that caused it
/// when there is one (P133).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    pub kind: ErrorKind,
    /// The RTSP method of the request it answers, if any; on the AirPlay 1
    /// path, for a connection that ended, of the request it left unanswered
    /// (P267).
    pub method: Option<Method>,
    /// The RTSP status code, if a response caused it.
    pub status: Option<u16>,
    /// The codec to retry with on a new connection: set when a receiver
    /// refused an ANNOUNCE offering PCM and also lists ALAC (P74).
    pub fallback: Option<Codec>,
    /// Set when a PairingFailed describes the receiver's state rather than
    /// the credentials (a pair-verify error item, P154): the speaker is
    /// retried as usual (P142), no sooner than this wait.
    pub retry_after: Option<Duration>,
    /// The wait a pairing error item asked for (P150, item 8).
    pub back_off: Option<Duration>,
    /// A short diagnostic for protocol errors. Never contains the password.
    pub detail: Option<&'static str>,
    /// What the connects of an Unreachable showed; `None` for any other
    /// kind and for an Unreachable no connect explains (P134, P262).
    pub unreachable: Option<UnreachableCause>,
}

/// What the failed connects of an Unreachable showed (P262).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnreachableCause {
    /// A connect was answered with a reset: the receiver's network is up.
    Refused,
    /// Every connect went unanswered for 5 s, or found the host or the
    /// network unreachable.
    NoAnswer,
}

impl UnreachableCause {
    /// The cause a failed connect's error gives, `None` for one that tells
    /// nothing about the receiver.
    pub fn of(error: &std::io::Error) -> Option<UnreachableCause> {
        use std::io::ErrorKind as Io;
        // EHOSTDOWN, which std leaves uncategorized: a Mac connect to a
        // listed receiver whose network sleeps ends in it.
        #[cfg(target_vendor = "apple")]
        const HOST_DOWN: Option<i32> = Some(64);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const HOST_DOWN: Option<i32> = Some(112);
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
        const HOST_DOWN: Option<i32> = None;
        if HOST_DOWN.is_some() && error.raw_os_error() == HOST_DOWN {
            return Some(UnreachableCause::NoAnswer);
        }
        match error.kind() {
            Io::ConnectionRefused | Io::ConnectionReset => Some(UnreachableCause::Refused),
            Io::TimedOut | Io::HostUnreachable | Io::NetworkUnreachable | Io::NetworkDown => {
                Some(UnreachableCause::NoAnswer)
            }
            _ => None,
        }
    }
}

/// The failed connects of one session, over all of its addresses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ConnectFailures {
    refused: bool,
    no_answer: bool,
    unexplained: bool,
    failed: u32,
    own_network: u32,
}

impl ConnectFailures {
    pub(crate) fn add(&mut self, cause: Option<UnreachableCause>) {
        self.failed += 1;
        match cause {
            Some(UnreachableCause::Refused) => self.refused = true,
            Some(UnreachableCause::NoAnswer) => self.no_answer = true,
            None => self.unexplained = true,
        }
    }

    /// One reset shows the receiver's network is up; an error that tells
    /// nothing leaves the cause unknown.
    pub(crate) fn cause(self) -> Option<UnreachableCause> {
        if self.refused {
            Some(UnreachableCause::Refused)
        } else if self.no_answer && !self.unexplained {
            Some(UnreachableCause::NoAnswer)
        } else {
            None
        }
    }

    /// Counts the next [`ConnectFailures::add`] as a failure of our own
    /// network (P142).
    pub(crate) fn add_own_network(&mut self) {
        self.own_network += 1;
    }

    /// Every connect failed on our own side.
    pub(crate) fn own_network(self) -> bool {
        self.failed > 0 && self.own_network == self.failed
    }
}

/// The detail of an Unreachable whose connects all failed on our own side:
/// the network down, no route to it, or no local address (P142).
pub(crate) const OWN_NETWORK: &str = "our network is down";

impl SessionError {
    /// The session never reached the receiver because our own network is
    /// down (P142).
    pub fn own_network(&self) -> bool {
        self.kind == ErrorKind::Unreachable && self.detail == Some(OWN_NETWORK)
    }

    /// The receiver closed or reset the session's RTSP or event connection,
    /// and neither side sent a TEARDOWN (P249).
    pub fn closed_by_receiver(&self) -> bool {
        self.kind == ErrorKind::Lost
            && matches!(
                self.detail,
                Some("connection closed" | "event connection closed")
            )
    }

    pub fn new(kind: ErrorKind) -> SessionError {
        SessionError {
            kind,
            method: None,
            status: None,
            fallback: None,
            retry_after: None,
            back_off: None,
            detail: None,
            unreachable: None,
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.kind)?;
        if let Some(method) = self.method {
            write!(f, " ({}", method.as_str())?;
            if let Some(status) = self.status {
                write!(f, " {status}")?;
            }
            f.write_str(")")?;
        }
        if let Some(detail) = self.detail {
            write!(f, ": {detail}")?;
        }
        if let Some(wait) = self.back_off {
            write!(f, " ({} s)", wait.as_secs())?;
        }
        Ok(())
    }
}

impl std::error::Error for SessionError {}

/// Something the host may want to show; the session goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// `Audio-Jack-Status: disconnected` (P24).
    JackDisconnected,
    /// `POST /auth-setup` failed; the session continues (P60).
    AuthSetupFailed { status: u16 },
    /// A failure status to SET_PARAMETER, GET_PARAMETER or FLUSH, or to the
    /// keep-alive OPTIONS of a running session other than a 401 (P131,
    /// P138); a failed metadata request lands here too (P127).
    RequestFailed { method: Method, status: u16 },
    /// PTP port 319 or 320 couldn't be bound, so a receiver that needs PTP
    /// timing is Unsupported; told once per sender (P158).
    PtpUnavailable,
    /// A speaker or target member with no address in the family the PTP
    /// service runs in plays without PTP; told once per speaker (P158,
    /// P179).
    PtpOutsideFamily,
    /// Three volume reads in a row failed on an AirPlay 2 session, which
    /// reads no more; told once per session (P184).
    VolumeReadsStopped,
    /// An artwork request was refused, or left unanswered (`status` none);
    /// the session falls back to the small image or sends no more artwork,
    /// and plays on. Told once per session (P185).
    ArtworkRefused { status: Option<u16> },
    /// The remote-control server couldn't listen on the session's local
    /// address, so the session plays without remote control (P190).
    RemoteControlUnavailable,
    /// The remote-control server's `_dacp._tcp` record couldn't be
    /// registered; the sessions play on (P188).
    RemoteControlNotAdvertised,
    /// The receiver's reported latency R_s needs a larger Lf than the
    /// sounding stream it joined can take: it plays in step at that Lf;
    /// told once per session (P201).
    LatencyShortfall {
        reported_us: u64,
        latency_frames: u32,
    },
    /// A SETPEERS update was refused (`status`) or left unanswered for
    /// 10 s (`status` none); the session plays on with the list it had.
    /// Told once per session (P210).
    PeersUpdateRefused { status: Option<u16> },
    /// The receiver announced a grandmaster that ranks ahead of the
    /// sender's, so it may follow another clock; told once per session
    /// (P206).
    GrandmasterOutranked,
}
