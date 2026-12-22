//! When to try a speaker again after its session ended with an error
//! (P142).
//!
//! While the host still wants a speaker, a failed session is followed by a
//! new one after 1, 2, 4, 8 and 16 s and then every 30 s, each a complete
//! new session with fresh identifiers. Kinds that need the user
//! ([`ErrorKind::needs_user`]: a missing or wrong password, pairing, an
//! unsupported receiver) stop the retries. [`Backoff`] is the sans-I/O
//! schedule; the sender's driver keeps one per speaker.

use std::time::{Duration, Instant};

use crate::error::ErrorKind;

/// The waits before the first retries after a loss (P142).
pub const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
];

/// The wait between retries once [`RETRY_DELAYS`] are used up (P142).
pub const RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// The longest wait after a failure of our own network (P142).
pub const OWN_NETWORK_RETRY: Duration = Duration::from_secs(5);

/// How long after a receiver closed a session that hadn't played a refused
/// connect means it is still starting again (P268).
pub const RESTART_WINDOW: Duration = Duration::from_secs(40);

/// The longest wait for the next connect in [`RESTART_WINDOW`] (P268).
pub const RESTART_RETRY: Duration = Duration::from_secs(5);

/// The longest back-off a receiver's pair-verify answer can impose before
/// a retry (P154).
pub const MAX_BACK_OFF: Duration = Duration::from_secs(600);

/// The wait before retry number `attempt`, counted from 0 since the last
/// time the speaker played (P142).
pub fn retry_delay(attempt: u32) -> Duration {
    usize::try_from(attempt)
        .ok()
        .and_then(|index| RETRY_DELAYS.get(index).copied())
        .unwrap_or(RETRY_INTERVAL)
}

/// One speaker's retry schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// Failed sessions since the speaker last played.
    failures: u32,
    /// What one second of [`RETRY_DELAYS`] and [`RETRY_INTERVAL`] lasts.
    unit: Duration,
    /// The last failure was our own network's: the next other outcome
    /// starts the schedule over.
    own_network: bool,
    /// When the receiver last closed a session that hadn't played (P268).
    closed_in_setup: Option<Instant>,
}

impl Default for Backoff {
    fn default() -> Backoff {
        Backoff::new()
    }
}

impl Backoff {
    pub fn new() -> Backoff {
        Backoff::with_unit(Duration::from_secs(1))
    }

    /// The schedule with each of its seconds lasting `unit`; a test picks a
    /// short one to see several retries quickly.
    pub fn with_unit(unit: Duration) -> Backoff {
        Backoff {
            failures: 0,
            unit,
            own_network: false,
            closed_in_setup: None,
        }
    }

    fn delay(&self) -> Duration {
        retry_delay(self.failures).mul_f64(self.unit.as_secs_f64())
    }

    /// A session ended with `kind` at `now`: the time the next session
    /// starts, or `None` when the kind needs the user and the retries stop
    /// (P142).
    pub fn on_failure(&mut self, kind: ErrorKind, now: Instant) -> Option<Instant> {
        if kind.needs_user() {
            return None;
        }
        self.after_own_network();
        let wait = self.delay();
        self.failures = self.failures.saturating_add(1);
        Some(now + wait)
    }

    /// A pair-verify refused for the receiver's state (P154) at `now`: the
    /// next session starts on the usual schedule, but no sooner than
    /// `wait`, which is capped at [`MAX_BACK_OFF`].
    pub fn on_receiver_state(&mut self, wait: Duration, now: Instant) -> Instant {
        self.after_own_network();
        let at = now + self.delay().max(wait.min(MAX_BACK_OFF));
        self.failures = self.failures.saturating_add(1);
        at
    }

    /// A session failed because our own network is down or has no route
    /// or address (P142): the schedule doesn't advance and the wait is at
    /// most [`OWN_NETWORK_RETRY`].
    pub fn on_own_network(&mut self, now: Instant) -> Instant {
        self.own_network = true;
        let most = OWN_NETWORK_RETRY.mul_f64(self.unit.as_secs_f64());
        now + self.delay().min(most)
    }

    /// The receiver closed a session that hadn't played at `now` (P268).
    pub fn on_closed_in_setup(&mut self, now: Instant) {
        self.closed_in_setup = Some(now);
    }

    /// A connect was refused at `now`: while the receiver may be starting
    /// again after such a close, the time the next session starts, with the
    /// schedule left where it is (P268); `None` at any other time.
    pub fn on_refused_connect(&mut self, now: Instant) -> Option<Instant> {
        let unit = self.unit.as_secs_f64();
        let starting = self.closed_in_setup.is_some_and(|closed| {
            now.saturating_duration_since(closed) < RESTART_WINDOW.mul_f64(unit)
        });
        starting.then(|| now + self.delay().min(RESTART_RETRY.mul_f64(unit)))
    }

    fn after_own_network(&mut self) {
        if std::mem::take(&mut self.own_network) {
            self.failures = 0;
        }
    }

    /// A session reached playing: the next loss starts the schedule again
    /// at 1 s.
    pub fn on_playing(&mut self) {
        self.failures = 0;
        self.own_network = false;
        self.closed_in_setup = None;
    }

    /// Failed sessions since the speaker last played.
    pub fn failures(&self) -> u32 {
        self.failures
    }
}
