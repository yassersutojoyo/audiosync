//! Linux's suspend and resume notices (S332): systemd-logind's
//! `PrepareForSleep` signal, counted on a thread of its own and taken by the
//! controller at its next poll, as Windows' are. A delay lock holds the
//! sleep back until the controller has taken the suspend, for at most
//! [`HOLD`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::audio::controller::PowerNotice;

/// How long a sleep is held for the controller's poll, well inside logind's
/// default `InhibitDelayMaxSec` of 5 s.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const HOLD: Duration = Duration::from_secs(1);

/// The system bus as the watch uses it.
pub trait SleepBus {
    /// Takes logind's delay lock on sleep; false when it is refused.
    fn inhibit(&mut self) -> bool;
    /// Lets the delay lock go.
    fn release(&mut self);
    /// The next `PrepareForSleep`: true before a sleep, false after the
    /// wake; `None` once the bus is gone.
    fn next(&mut self) -> Option<bool>;
}

/// The notices counted for the whole process.
#[derive(Default)]
pub struct SleepCounts {
    suspends: AtomicU32,
    resumes: AtomicU32,
    taken: AtomicU32,
}

/// Counts the bus's notices until it is gone, holding each sleep up to
/// `hold` for the controller to take the suspend.
pub fn follow(bus: &mut impl SleepBus, counts: &SleepCounts, hold: Duration) {
    bus.inhibit();
    while let Some(going) = bus.next() {
        if going {
            let suspends = counts.suspends.fetch_add(1, Ordering::Relaxed) + 1;
            let since = Instant::now();
            while counts.taken.load(Ordering::Relaxed) < suspends && since.elapsed() < hold {
                std::thread::sleep(Duration::from_millis(10));
            }
            bus.release();
        } else {
            counts.resumes.fetch_add(1, Ordering::Relaxed);
            bus.inhibit();
        }
    }
}

/// The notices counted since the last call.
pub struct SleepWatch {
    counts: Arc<SleepCounts>,
    suspends: u32,
    resumes: u32,
}

impl SleepWatch {
    pub fn new(counts: Arc<SleepCounts>) -> SleepWatch {
        let suspends = counts.suspends.load(Ordering::Relaxed);
        let resumes = counts.resumes.load(Ordering::Relaxed);
        SleepWatch {
            counts,
            suspends,
            resumes,
        }
    }

    /// The notices since the last call. Both kinds since then mean the
    /// machine slept and woke between two polls.
    pub fn take(&mut self) -> Vec<PowerNotice> {
        let suspends = self.counts.suspends.load(Ordering::Relaxed);
        let resumes = self.counts.resumes.load(Ordering::Relaxed);
        let mut notices = Vec::new();
        if suspends != self.suspends {
            notices.push(PowerNotice::Suspend);
            self.counts.taken.fetch_max(suspends, Ordering::Relaxed);
        }
        if resumes != self.resumes {
            notices.push(PowerNotice::Resume);
        }
        self.suspends = suspends;
        self.resumes = resumes;
        notices
    }
}

/// Follows logind from the first call on, once per process; without it
/// (no system bus, no logind, a sandbox) the failure is logged once and no
/// notice comes, and a wake is found by the clock only.
#[cfg(target_os = "linux")]
pub fn start() -> SleepWatch {
    static COUNTS: std::sync::OnceLock<Arc<SleepCounts>> = std::sync::OnceLock::new();
    let counts = COUNTS.get_or_init(|| {
        let counts = Arc::new(SleepCounts::default());
        let fed = Arc::clone(&counts);
        let started = logind::Logind::connect().and_then(|mut bus| {
            std::thread::Builder::new()
                .name("logind sleep".to_owned())
                .spawn(move || follow(&mut bus, &fed, HOLD))
                .map_err(|error| zbus::Error::Failure(error.to_string()))
        });
        if let Err(error) = started {
            let log = crate::debug_log::DebugLog::appending_from_env();
            log.log(|| {
                format!("no sleep notices from logind ({error}); a wake is found by the clock only")
            });
            log.flush(Duration::from_secs(1));
        }
        counts
    });
    SleepWatch::new(Arc::clone(counts))
}

#[cfg(target_os = "linux")]
mod logind {
    use zbus::blocking::proxy::SignalIterator;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::OwnedFd;

    use super::SleepBus;

    pub struct Logind {
        manager: Proxy<'static>,
        signals: SignalIterator<'static>,
        // logind holds the sleep while this descriptor is open.
        lock: Option<OwnedFd>,
    }

    impl Logind {
        pub fn connect() -> zbus::Result<Logind> {
            let connection = Connection::system()?;
            let manager = Proxy::new(
                &connection,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            )?;
            let signals = manager.receive_signal("PrepareForSleep")?;
            Ok(Logind {
                manager,
                signals,
                lock: None,
            })
        }
    }

    impl SleepBus for Logind {
        fn inhibit(&mut self) -> bool {
            let reply = self.manager.call(
                "Inhibit",
                &(
                    "sleep",
                    "AudioSync",
                    "Notes the speakers' state before the sleep",
                    "delay",
                ),
            );
            self.lock = reply.ok();
            self.lock.is_some()
        }

        fn release(&mut self) {
            self.lock = None;
        }

        fn next(&mut self) -> Option<bool> {
            loop {
                if let Ok(going) = self.signals.next()?.body().deserialize::<bool>() {
                    return Some(going);
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub struct FakeBus {
        pub signals: Vec<bool>,
        pub calls: Vec<&'static str>,
    }

    impl SleepBus for FakeBus {
        fn inhibit(&mut self) -> bool {
            self.calls.push("inhibit");
            true
        }

        fn release(&mut self) {
            self.calls.push("release");
        }

        fn next(&mut self) -> Option<bool> {
            if self.signals.is_empty() {
                None
            } else {
                Some(self.signals.remove(0))
            }
        }
    }

    #[test]
    fn the_lock_is_let_go_for_the_sleep_and_taken_again_at_the_wake() {
        let counts = SleepCounts::default();
        let mut bus = FakeBus {
            signals: vec![true, false],
            calls: Vec::new(),
        };
        follow(&mut bus, &counts, Duration::ZERO);
        assert_eq!(bus.calls, ["inhibit", "release", "inhibit"]);
    }
}
