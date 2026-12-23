//! Audio priority for the threads that feed the network speakers on Linux
//! (S323, C144). An app may not raise its own threads there, so RealtimeKit,
//! the system service desktops run for that, is asked over D-Bus.

use std::future::poll_fn;
use std::io;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::thread;
use std::time::Duration;

use zbus::blocking::Connection;
use zbus::connection;
use zbus::zvariant::OwnedValue;

use crate::debug_log::DebugLog;

const SERVICE: &str = "org.freedesktop.RealtimeKit1";
const OBJECT: &str = "/org/freedesktop/RealtimeKit1";
const ANSWER: Duration = Duration::from_secs(5);

/// Asks for the calling thread, on a thread of its own so that a slow service
/// holds up no sound. A refused thread is not asked for again, and the first
/// refusal of a run is logged.
pub fn raise_this_thread() {
    static NOTED: AtomicBool = AtomicBool::new(false);
    // SAFETY: takes nothing and cannot fail.
    let caller = unsafe { libc::gettid() } as u64;
    let _ = thread::Builder::new()
        .name("audio-priority".to_owned())
        .spawn(move || {
            let raised = connection::Builder::system()
                .and_then(|bus| login(bus, ANSWER))
                .and_then(|bus| raise(&bus, caller));
            if let Some(line) = refusal_note(raised, &NOTED) {
                let log = DebugLog::appending_from_env();
                log.log(|| line);
                log.flush(Duration::from_secs(1));
            }
        });
}

/// Logs in to `bus`; the login and each call after it wait at most `limit`.
fn login(bus: connection::Builder<'_>, limit: Duration) -> zbus::Result<Connection> {
    let mut login = pin!(bus.method_timeout(limit).build());
    let mut late = async_io::Timer::after(limit);
    async_io::block_on(poll_fn(|cx| match login.as_mut().poll(cx) {
        Poll::Pending => Pin::new(&mut late)
            .poll(cx)
            .map(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into())),
        done => done,
    }))
    .map(Connection::from)
}

/// Has RealtimeKit give `thread` the lowest nice value it grants.
fn raise(bus: &Connection, thread: u64) -> zbus::Result<()> {
    let lowest: i32 = bus
        .call_method(
            Some(SERVICE),
            OBJECT,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(SERVICE, "MinNiceLevel"),
        )?
        .body()
        .deserialize::<OwnedValue>()?
        .try_into()?;
    bus.call_method(
        Some(SERVICE),
        OBJECT,
        Some(SERVICE),
        "MakeThreadHighPriority",
        &(thread, lowest),
    )?;
    Ok(())
}

/// The debug line for a refused or absent service, the first time only.
fn refusal_note(raised: zbus::Result<()>, noted: &AtomicBool) -> Option<String> {
    let error = raised.err()?;
    if noted.swap(true, Ordering::Relaxed) {
        return None;
    }
    Some(format!(
        "network speakers: RealtimeKit gave a thread no audio priority ({error}); it stays at normal priority, and later refusals are not logged"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex, mpsc};
    use zbus::blocking::connection::Builder;

    struct FakeKit {
        asked: Arc<Mutex<Vec<(u64, i32)>>>,
        refuses: bool,
    }

    #[zbus::interface(name = "org.freedesktop.RealtimeKit1")]
    impl FakeKit {
        #[zbus(property)]
        fn min_nice_level(&self) -> i32 {
            -15
        }

        fn make_thread_high_priority(&self, thread: u64, nice: i32) -> zbus::fdo::Result<()> {
            self.asked.lock().unwrap().push((thread, nice));
            if self.refuses {
                return Err(zbus::fdo::Error::AccessDenied("no active session".into()));
            }
            Ok(())
        }
    }

    // One test: the fake holds the service's name on the session bus of
    // dbus-run-session, where no real RealtimeKit is.
    // covers: S323
    #[test]
    fn realtime_kit_is_asked_for_the_thread_and_a_refusal_or_its_absence_is_noted_once() {
        let session = || Builder::session().expect("run the tests under dbus-run-session");
        let bus = session().build().expect("connected");
        let noted = AtomicBool::new(false);
        let absent = refusal_note(raise(&bus, 7), &noted).expect("an absent service is noted");
        assert!(absent.contains("it stays at normal priority"), "{absent}");
        for refuses in [false, true] {
            let asked = Arc::default();
            let kit = session()
                .name(SERVICE)
                .unwrap()
                .serve_at(
                    OBJECT,
                    FakeKit {
                        asked: Arc::clone(&asked),
                        refuses,
                    },
                )
                .unwrap()
                .build()
                .expect("the fake RealtimeKit is on the bus");
            let raised = raise(&bus, 4242);
            assert_eq!(raised.is_err(), refuses, "{raised:?}");
            assert_eq!(*asked.lock().unwrap(), [(4242, -15)]);
            assert_eq!(refusal_note(raised, &noted), None, "noted before");
            drop(kit);
        }
    }

    // covers: S323
    #[test]
    fn a_bus_that_never_answers_the_login_is_given_up() {
        let (ours, _silent) = UnixStream::pair().expect("a socket pair");
        let (tell, told) = mpsc::channel();
        thread::spawn(move || {
            let bus = connection::Builder::async_io_unix_stream(ours);
            let _ = tell.send(login(bus, Duration::from_millis(50)).map(drop));
        });
        let answer = told.recv_timeout(Duration::from_secs(10));
        assert!(matches!(answer, Ok(Err(_))), "{answer:?}");
    }
}
