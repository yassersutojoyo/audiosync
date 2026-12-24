//! Recovery after the sender's own `LAUNCH` or `LOAD` reached the device
//! but the channel dropped before its answer: what the device then runs is
//! the sender's own work, not another sender's.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::{DEFAULT_MEDIA_RECEIVER, NS_MEDIA, NS_RECEIVER, PLATFORM};
use audiosync_cast::session::{CastSession, SessionConfig, SessionEnd, SessionEvent};
use common::{Behavior, Command, FakeDevice, OnLaunch, OnLoad, OnMediaStatus, app, media_status};

struct Feed {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn feed(writer: AudioWriter) -> Feed {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = thread::spawn(move || {
        let block = vec![9i16; 960];
        let start = Instant::now();
        let mut written = 0u32;
        while !flag.load(Ordering::SeqCst) {
            writer.write_i16(&block);
            written += 1;
            let next = start + Duration::from_millis(10) * written;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Feed {
        stop,
        thread: Some(thread),
    }
}

fn start(device: &FakeDevice) -> (CastSession, Feed) {
    let (writer, reader) = audio_ring(48_000);
    let feed = feed(writer);
    let config = SessionConfig {
        addresses: vec![device.address],
        format: StreamFormat::wav(48_000).expect("rate"),
        metadata: Metadata::default(),
        artwork: None,
        group: None,
        records: None,
        fingerprints: None,
        auth: None,
    };
    let selected = Arc::new(AtomicBool::new(true));
    let session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    (session, feed)
}

fn run_until(
    session: &mut CastSession,
    limit: Duration,
    mut done: impl FnMut(&SessionEvent) -> bool,
) -> Vec<SessionEvent> {
    let until = Instant::now() + limit;
    let mut seen = Vec::new();
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        let mut matched = false;
        while let Some(event) = session.poll_event() {
            matched |= done(&event);
            seen.push(event);
        }
        if matched {
            return seen;
        }
    }
    panic!("no matching event in {limit:?}: {seen:?}");
}

fn ends_or_recovers(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
    )
}

// covers: C81
#[test]
fn a_relaunch_cut_off_before_its_answer_is_not_a_takeover() {
    // The start reuses a running app, so the relaunch is the device's first
    // LAUNCH, the one it starts without answering.
    let device = FakeDevice::start(Behavior {
        apps: vec![app(DEFAULT_MEDIA_RECEIVER, "kept", "kept-transport")],
        on_launch: OnLaunch::IgnoreOnce,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    let log = Arc::clone(&device.log);
    let commands = device.commands();
    let cutter = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            let launched = log.lock().expect("log").iter().any(|message| {
                message.namespace == NS_RECEIVER
                    && message
                        .payload_utf8
                        .as_deref()
                        .is_some_and(|text| text.contains("\"LAUNCH\""))
            });
            if launched {
                // The device restarting: it runs the app our LAUNCH asked
                // for, and the channel drops before the status says so.
                let started = app(DEFAULT_MEDIA_RECEIVER, "ours-late", "ours-late-transport");
                let _ = commands.send(Command::SetApps(vec![started]));
                let _ = commands.send(Command::AppMedia(None));
                let _ = commands.send(Command::DropConnection);
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    cutter.join().expect("cutter");
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::TakenOver))),
        "the app our own LAUNCH started is not another sender's: {seen:?}"
    );
    assert!(!session.is_ended(), "{seen:?}");
    session.stop();
    device.join();
}

/// A relaunch whose LAUNCH starts the app `adopted-transport` and is cut
/// off before its answer, the app then holding `media`; the events up to
/// the end or the recovery.
fn cut_off_relaunch(media: Option<&str>) -> (FakeDevice, CastSession, Feed, Vec<SessionEvent>) {
    let device = FakeDevice::start(Behavior {
        apps: vec![app(DEFAULT_MEDIA_RECEIVER, "kept", "kept-transport")],
        on_launch: OnLaunch::IgnoreOnce,
        ..Behavior::default()
    });
    let (mut session, feed) = start(&device);
    let log = Arc::clone(&device.log);
    let commands = device.commands();
    let media = media.map(str::to_owned);
    let cutter = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            let launched = log.lock().expect("log").iter().any(|message| {
                message.namespace == NS_RECEIVER
                    && message
                        .payload_utf8
                        .as_deref()
                        .is_some_and(|text| text.contains("\"LAUNCH\""))
            });
            if launched {
                let started = app(DEFAULT_MEDIA_RECEIVER, "adopted", "adopted-transport");
                let _ = commands.send(Command::SetApps(vec![started]));
                let _ = commands.send(Command::AppMedia(media));
                let _ = commands.send(Command::DropConnection);
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    cutter.join().expect("cutter");
    (device, session, feed, seen)
}

fn sent_to_adopted(device: &FakeDevice, kind: &str) -> usize {
    device
        .received()
        .into_iter()
        .filter(|(destination, ns, payload)| {
            destination == "adopted-transport" && ns == NS_MEDIA && payload["type"] == kind
        })
        .count()
}

// covers: C81
#[test]
fn an_adopted_app_without_media_gets_our_load() {
    let (device, session, _feed, seen) = cut_off_relaunch(None);
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    assert_eq!(sent_to_adopted(&device, "LOAD"), 1, "{seen:?}");
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C43, C81
#[test]
fn an_adopted_app_playing_other_content_was_taken_over() {
    let (device, session, _feed, seen) = cut_off_relaunch(Some(ELSEWHERE));
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::TakenOver))),
        "{seen:?}"
    );
    assert_eq!(
        sent_to_adopted(&device, "LOAD"),
        0,
        "no LOAD to another's app"
    );
    assert_eq!(
        sent_to_adopted(&device, "STOP"),
        0,
        "no STOP to another's app"
    );
    assert!(
        !device
            .payloads(NS_RECEIVER, "STOP")
            .iter()
            .any(|payload| payload["sessionId"] == "adopted"),
        "no receiver STOP of another's app"
    );
    assert!(session.is_ended());
    device.join();
}

const ELSEWHERE: &str = "http://192.0.2.9/elsewhere";

/// As [`cut_off_relaunch`], with the adopted app leaving the sender's
/// question for its media open; `then` runs once that question arrived.
fn probe_left_open(
    then: impl FnOnce(&mpsc::Sender<Command>) + Send + 'static,
) -> (FakeDevice, CastSession, Feed) {
    probed(OnMediaStatus::Ignore, then)
}

/// [`probe_left_open`] with the adopted app answering as `on_media_status`.
fn probed(
    on_media_status: OnMediaStatus,
    then: impl FnOnce(&mpsc::Sender<Command>) + Send + 'static,
) -> (FakeDevice, CastSession, Feed) {
    let device = FakeDevice::start(Behavior {
        apps: vec![app(DEFAULT_MEDIA_RECEIVER, "kept", "kept-transport")],
        on_launch: OnLaunch::IgnoreOnce,
        on_media_status,
        ..Behavior::default()
    });
    let (session, feed) = start(&device);
    let log = Arc::clone(&device.log);
    let commands = device.commands();
    let received = move |destination: &str, kind: &str| {
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            if log.lock().expect("log").iter().any(|message| {
                message.destination_id == destination
                    && message
                        .payload_utf8
                        .as_deref()
                        .is_some_and(|text| text.contains(kind))
            }) {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    };
    thread::spawn(move || {
        if !received(PLATFORM, "\"LAUNCH\"") {
            return;
        }
        let started = app(DEFAULT_MEDIA_RECEIVER, "adopted", "adopted-transport");
        let _ = commands.send(Command::SetApps(vec![started]));
        let _ = commands.send(Command::DropConnection);
        if received("adopted-transport", "\"GET_STATUS\"") {
            then(&commands);
        }
    });
    (device, session, feed)
}

fn assert_adopted_app_left_alone(device: &FakeDevice, seen: &[SessionEvent]) {
    assert!(device.wait_for_hangup(Duration::from_secs(10)));
    assert_eq!(sent_to_adopted(device, "LOAD"), 0, "no LOAD: {seen:?}");
    assert_eq!(sent_to_adopted(device, "STOP"), 0, "no STOP: {seen:?}");
    assert!(
        !device
            .payloads(NS_RECEIVER, "STOP")
            .iter()
            .any(|payload| payload["sessionId"] == "adopted"),
        "no receiver STOP: {seen:?}"
    );
}

// covers: C43, C81
#[test]
fn an_adopted_app_is_not_stopped_when_the_user_deselects_before_its_media_is_known() {
    let (deselect, selected) = mpsc::channel::<Arc<AtomicBool>>();
    let (device, mut session, _feed) = probe_left_open(move |_| {
        if let Ok(selected) = selected.recv() {
            selected.store(false, Ordering::SeqCst);
        }
    });
    deselect.send(session.selected()).expect("probe thread");
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        matches!(
            seen.last(),
            Some(SessionEvent::Ended(SessionEnd::Deselected))
        ),
        "{seen:?}"
    );
    assert_adopted_app_left_alone(&device, &seen);
    device.join();
}

// covers: C43, C81
#[test]
fn an_adopted_app_is_asked_again_for_its_media_after_a_drop_before_the_answer() {
    let (device, mut session, _feed) = probe_left_open(|commands| {
        let _ = commands.send(Command::AppMedia(Some(ELSEWHERE.to_owned())));
        let _ = commands.send(Command::DropConnection);
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), |event| {
        matches!(event, SessionEvent::Ended(_) | SessionEvent::Reloaded)
    });
    assert!(
        matches!(
            seen.last(),
            Some(SessionEvent::Ended(SessionEnd::TakenOver))
        ),
        "{seen:?}"
    );
    assert_adopted_app_left_alone(&device, &seen);
    device.join();
}

// covers: C43, C81, C86
#[test]
fn an_adopted_app_that_never_answered_gets_no_load_when_a_reload_is_due() {
    let (device, mut session, _feed) = probe_left_open(|commands| {
        let _ = commands.send(Command::AppMedia(Some(ELSEWHERE.to_owned())));
    });
    device.send(Command::ClearApps);
    let failed = media_status("kept-transport", 0, 1, "IDLE", Some("ERROR"));
    device.send(Command::Send(failed));
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    assert!(
        matches!(
            seen.last(),
            Some(SessionEvent::Ended(SessionEnd::TakenOver))
        ),
        "{seen:?}"
    );
    assert_adopted_app_left_alone(&device, &seen);
    device.join();
}

// covers: C81
#[test]
fn an_adopted_app_asked_again_after_a_drop_gets_our_load_when_it_holds_no_media() {
    let (device, mut session, _feed) = probe_left_open(|commands| {
        let _ = commands.send(Command::AppMedia(None));
        let _ = commands.send(Command::DropConnection);
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    session.run_for(Duration::from_millis(500));
    assert_eq!(sent_to_adopted(&device, "LOAD"), 1, "{seen:?}");
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C43, C81
#[test]
fn an_adopted_app_another_sender_loads_on_moments_later_was_taken_over() {
    // Its LAUNCH came first; its LOAD follows our question for the media.
    let (device, mut session, _feed) = probed(OnMediaStatus::Empty, |commands| {
        thread::sleep(Duration::from_secs(1));
        let _ = commands.send(Command::AppMedia(Some(ELSEWHERE.to_owned())));
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    session.stop();
    assert!(
        matches!(
            seen.last(),
            Some(SessionEvent::Ended(SessionEnd::TakenOver))
        ),
        "{seen:?}"
    );
    assert_adopted_app_left_alone(&device, &seen);
    device.join();
}

// covers: C81
#[test]
fn a_channel_that_drops_right_after_listing_the_adopted_app_is_replaced() {
    let device = FakeDevice::start(Behavior {
        apps: vec![app(DEFAULT_MEDIA_RECEIVER, "kept", "kept-transport")],
        on_launch: OnLaunch::IgnoreOnce,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    let log = Arc::clone(&device.log);
    let commands = device.commands();
    thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        let received = |kind: &str, count: usize| {
            while Instant::now() < until {
                let log = log.lock().expect("log").clone();
                let of_kind = log.iter().filter(|message| {
                    message.namespace == NS_RECEIVER
                        && message
                            .payload_utf8
                            .as_deref()
                            .is_some_and(|text| text.contains(kind))
                });
                if of_kind.count() >= count {
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
        };
        received("\"LAUNCH\"", 1);
        let started = app(DEFAULT_MEDIA_RECEIVER, "adopted", "adopted-transport");
        let _ = commands.send(Command::SetApps(vec![started]));
        let _ = commands.send(Command::AppMedia(None));
        let _ = commands.send(Command::DropConnection);
        // The start's, two for the relaunch, which looks again right before
        // its LAUNCH (C150), and this connection's.
        received("\"GET_STATUS\"", 4);
        let _ = commands.send(Command::DropConnection);
    });
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(30), ends_or_recovers);
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    assert_eq!(device.connection_count(), 4, "{seen:?}");
    session.stop();
    device.join();
}

// covers: C81, C83, C86
#[test]
fn a_resync_load_cut_off_before_its_answer_is_not_a_takeover() {
    let device = FakeDevice::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::DropAfterStart],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    session.run_for(Duration::from_secs(1));
    // The device plays the media session our Resync LOAD started; only its
    // answer was lost with the channel.
    let _ = session.resync();
    let until = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    while Instant::now() < until && !session.is_ended() {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            seen.push(event);
        }
    }
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::TakenOver))),
        "the media session our own LOAD started is not another sender's: {seen:?}"
    );
    assert!(!session.is_ended(), "{seen:?}");
    session.stop();
    device.join();
}
