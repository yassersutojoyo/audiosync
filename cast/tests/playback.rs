//! Whole sessions against the fake device over TLS and HTTP on 127.0.0.1
//! (sections 5 to 8): the stream URL, playback, errors, recovery, Resync,
//! diagnostics, volume and teardown.

mod common;

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::channel::new_volume_ask;
use audiosync_cast::client::DeviceAuth;
use audiosync_cast::device_keys::DeviceKeyBook;
use audiosync_cast::discovery::{BrowseEvent, DeviceKey, DeviceList, ServiceRecord};
use audiosync_cast::error::{ConnectError, EndReason, ReconnectPacer};
use audiosync_cast::group::GroupRecords;
use audiosync_cast::media::{IdleReason, MediaError, Metadata, VolumeError};
use audiosync_cast::message::{
    CastMessage, DEFAULT_MEDIA_RECEIVER, NS_CONNECTION, NS_MEDIA, NS_RECEIVER, PLATFORM,
};
use audiosync_cast::session::{
    AskedVolume, CastSession, Diagnostics, LagRule, SessionConfig, SessionEnd, SessionError,
    SessionEvent, connect_retrying,
};
use common::{
    Behavior, Command, FakeDevice, OnLaunch, OnLoad, OnMediaStatus, app, ended_in_use, http,
    json_message, media_status, move_records,
};
use serde_json::{Value, json};

/// How long a wait for the fake device's side of a finished teardown may
/// take before the test calls it a hang. Not a latency the code promises.
const HANG_GUARD: Duration = Duration::from_secs(10);

struct Feed {
    stop: Arc<AtomicBool>,
    /// Milliseconds of its gaps over 100 ms between two writes, the ones
    /// C52 pays with silence.
    late_ms: Arc<AtomicU64>,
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

/// The host's capture: 10 ms of `value` every 10 ms.
fn feed(writer: AudioWriter, value: i16) -> Feed {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let late_ms = Arc::new(AtomicU64::new(0));
    let late = Arc::clone(&late_ms);
    let thread = thread::spawn(move || {
        let block = vec![value; 960];
        let start = Instant::now();
        let mut last = start;
        let mut written = 0u32;
        while !flag.load(Ordering::SeqCst) {
            let gap = last.elapsed();
            last += gap;
            if gap > Duration::from_millis(100) {
                late.fetch_add(gap.as_millis() as u64, Ordering::SeqCst);
            }
            writer.write_i16(&block);
            written += 1;
            let next = start + Duration::from_millis(10) * written;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Feed {
        stop,
        late_ms,
        thread: Some(thread),
    }
}

fn config(device: &FakeDevice) -> SessionConfig {
    SessionConfig {
        addresses: vec![device.address],
        format: StreamFormat::wav(48_000).expect("rate"),
        metadata: Metadata {
            title: Some("First".to_owned()),
            ..Metadata::default()
        },
        artwork: None,
        group: None,
        records: None,
        fingerprints: None,
        auth: None,
    }
}

fn try_start(device: &FakeDevice) -> (Result<CastSession, SessionError>, Feed) {
    let (writer, reader) = audio_ring(48_000);
    let feed = feed(writer, 9);
    let selected = Arc::new(AtomicBool::new(true));
    let session = CastSession::start(config(device), reader, selected, |_, _| {});
    (session, feed)
}

fn start(device: &FakeDevice) -> (CastSession, Feed) {
    let (session, feed) = try_start(device);
    (session.expect("plays"), feed)
}

/// Runs the session until an event matches, up to `limit`; returns every
/// event seen.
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

fn count(device: &FakeDevice, namespace: &str, kind: &str) -> usize {
    device.payloads(namespace, kind).len()
}

/// The 16-bit samples in the first fetch's body after its WAV header chunk.
fn fetched_samples(device: &FakeDevice) -> Vec<i16> {
    let body = device.fetches()[0].body.clone();
    http::chunks(&body)
        .iter()
        .skip(1)
        .flat_map(|chunk| chunk.as_chunks::<2>().0.iter())
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect()
}

fn diagnostics(events: &[SessionEvent]) -> Option<Diagnostics> {
    events.iter().rev().find_map(|event| match event {
        SessionEvent::Diagnostics(diagnostics) => Some(diagnostics.clone()),
        _ => None,
    })
}

// covers: C9, C22, C55
#[test]
fn a_session_streams_from_the_channel_local_address_and_sends_no_host_data() {
    let device = FakeDevice::start(Behavior::default());
    let (session, _feed) = start(&device);
    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert_eq!(loads.len(), 1);
    let url = loads[0]["media"]["contentId"].as_str().expect("a URL");
    assert_eq!(url, session.stream_url());
    let (address, _) = http::split_url(url).expect("an IP literal, never a name");
    assert!(
        address.ip().is_loopback(),
        "the local address of the channel"
    );
    let fetches = device.fetches();
    assert_eq!(http::status(&fetches[0].head), 200);

    let wire: Vec<String> = device
        .received()
        .iter()
        .map(|(_, _, payload)| payload.to_string())
        .collect();
    for name in ["COMPUTERNAME", "HOSTNAME", "USERNAME", "USER"] {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        if value.len() < 3 {
            continue;
        }
        let value = value.to_ascii_lowercase();
        assert!(
            wire.iter()
                .all(|text| !text.to_ascii_lowercase().contains(&value)),
            "{name} went on the wire"
        );
    }
    // The only address on the wire is the stream URL's.
    let urls = wire.iter().filter(|text| text.contains("http://")).count();
    assert_eq!(urls, 1);
    session.stop();
    device.join();
}

// covers: C56, C85
#[test]
fn a_device_that_never_fetches_ends_the_attempt_with_the_firewall_message() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::NoFetch,
        ..Behavior::default()
    });
    let started = Instant::now();
    let (result, _feed) = try_start(&device);
    let elapsed = started.elapsed();
    let Err(SessionError::Media(MediaError::NoFetch)) = result else {
        panic!("expected NoFetch, got {result:?}");
    };
    assert!(elapsed >= Duration::from_secs(10), "{elapsed:?}");
    assert!(
        MediaError::NoFetch
            .to_string()
            .contains("could not reach this computer")
    );
    assert!(
        device.wait_for_count("STOP", 2, Duration::from_secs(2)),
        "the attempt tore down the app it launched"
    );
    device.join();
}

// covers: C83
#[test]
fn a_load_error_ends_the_start_with_its_reason() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::Error("LOAD_FAILED", json!({"detailedErrorCode": 104})),
        ..Behavior::default()
    });
    let (result, _feed) = try_start(&device);
    let Err(SessionError::Media(MediaError::LoadFailed {
        detailed_error_code: Some(104),
    })) = result
    else {
        panic!("expected LOAD_FAILED, got {result:?}");
    };
    assert_eq!(
        count(&device, NS_RECEIVER, "STOP"),
        1,
        "the app it launched"
    );
    device.join();
}

// covers: C86
#[test]
fn playback_ends_are_handled_by_their_reason() {
    // Two unrequested FINISHED within the window: one reload, then the end.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "IDLE",
        Some("FINISHED"),
    )));
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Reloaded)
    });
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        2,
        "IDLE",
        Some("FINISHED"),
    )));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        seen.iter().any(|event| matches!(
            event,
            SessionEvent::Ended(SessionEnd::Failed(SessionError::Media(MediaError::Idle(
                IdleReason::Finished
            ))))
        )),
        "{seen:?}"
    );
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2, "one reload LOAD");
    device.join();

    // ERROR: recovery once, then the end.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "IDLE",
        Some("ERROR"),
    )));
    run_until(&mut session, Duration::from_secs(15), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    assert_eq!(device.connection_count(), 2, "handled as C81: a reconnect");
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    assert_eq!(
        count(&device, NS_RECEIVER, "LAUNCH"),
        1,
        "the app still ran"
    );
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        2,
        "IDLE",
        Some("ERROR"),
    )));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::Failed(_)))),
        "{seen:?}"
    );
    device.join();

    // INTERRUPTED: someone else took over; no reload, no relaunch.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "IDLE",
        Some("INTERRUPTED"),
    )));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(seen.iter().any(ended_in_use), "{seen:?}");
    thread::sleep(Duration::from_millis(200));
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1);
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 1);
    assert_eq!(
        count(&device, NS_MEDIA, "STOP"),
        0,
        "not the sender's to stop"
    );
    device.join();
}

fn send_finished(device: &FakeDevice, media_session_id: i64) {
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        media_session_id,
        "IDLE",
        Some("FINISHED"),
    )));
}

/// A session clock that moves only when the test moves it.
fn fake_clock(session: &mut CastSession) -> Arc<Mutex<Duration>> {
    let offset = Arc::new(Mutex::new(Duration::ZERO));
    let base = Instant::now();
    let read = Arc::clone(&offset);
    session.set_clock(Arc::new(move || base + *read.lock().expect("clock")));
    offset
}

// covers: C86
#[test]
fn every_unrequested_finished_reloads_unless_the_previous_one_was_within_the_window() {
    // Twenty minutes apart on the session's clock: a reload each, and the
    // session plays on.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let clock = fake_clock(&mut session);
    for media_session_id in [1, 2] {
        send_finished(&device, media_session_id);
        run_until(&mut session, Duration::from_secs(10), |event| {
            matches!(event, SessionEvent::Reloaded)
        });
        *clock.lock().expect("clock") += Duration::from_secs(20 * 60);
    }
    assert_eq!(
        count(&device, NS_MEDIA, "LOAD"),
        3,
        "a reload LOAD per FINISHED"
    );
    session.run_for(Duration::from_millis(500));
    assert!(!session.is_ended());
    session.stop();
    device.join();

    // Thirty seconds apart: one reload, then the end with FINISHED.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let clock = fake_clock(&mut session);
    send_finished(&device, 1);
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Reloaded)
    });
    *clock.lock().expect("clock") += Duration::from_secs(30);
    send_finished(&device, 2);
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        seen.iter().any(|event| matches!(
            event,
            SessionEvent::Ended(SessionEnd::Failed(SessionError::Media(MediaError::Idle(
                IdleReason::Finished
            ))))
        )),
        "{seen:?}"
    );
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2, "one reload LOAD");
    device.join();

    // A shortened window on the real clock: two windows apart reloads again.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let window = Duration::from_millis(300);
    session.set_finished_window(window);
    for media_session_id in [1, 2] {
        send_finished(&device, media_session_id);
        run_until(&mut session, Duration::from_secs(10), |event| {
            matches!(event, SessionEvent::Reloaded)
        });
        thread::sleep(window * 2);
    }
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 3);
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C86
#[test]
fn an_error_after_a_minute_of_play_since_the_last_recovery_recovers_again() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let clock = fake_clock(&mut session);
    for media_session_id in [1, 2] {
        device.send(Command::Send(media_status(
            "transport-1",
            0,
            media_session_id,
            "IDLE",
            Some("ERROR"),
        )));
        let seen = run_until(&mut session, Duration::from_secs(15), |event| {
            matches!(
                event,
                SessionEvent::Recovered { .. } | SessionEvent::Ended(_)
            )
        });
        assert!(
            seen.iter()
                .any(|event| matches!(event, SessionEvent::Recovered { .. })),
            "{seen:?}"
        );
        *clock.lock().expect("clock") += ReconnectPacer::HEALTHY;
    }
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C81, C86
#[test]
fn outages_that_end_the_devices_fetch_never_end_a_session_only_a_refused_stream_does() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let _clock = fake_clock(&mut session);
    let error = |media_session_id| {
        Command::Send(media_status(
            "transport-1",
            0,
            media_session_id,
            "IDLE",
            Some("ERROR"),
        ))
    };
    let loaded_again = |session: &mut CastSession, loads: usize| {
        run_until(session, Duration::from_secs(30), |event| match event {
            SessionEvent::Ended(_) => true,
            SessionEvent::Recovered { .. } => count(&device, NS_MEDIA, "LOAD") == loads,
            _ => false,
        })
    };

    // The device says so when the session comes back to it.
    device.send(Command::FetchDied);
    device.send(Command::DropConnection);
    let seen = loaded_again(&mut session, 2);
    assert!(!session.is_ended(), "first outage: {seen:?}");
    // Or only a moment later.
    device.send(Command::DropConnection);
    run_until(&mut session, Duration::from_secs(30), ended_or_recovered);
    device.send(error(2));
    let seen = loaded_again(&mut session, 3);
    assert!(!session.is_ended(), "second outage: {seen:?}");

    // With no outage before it, an ERROR is the device's own: once, then the end.
    device.send(error(3));
    let seen = loaded_again(&mut session, 4);
    assert!(!session.is_ended(), "first refusal: {seen:?}");
    device.send(error(4));
    let seen = run_until(&mut session, Duration::from_secs(30), ended_or_recovered);
    assert!(
        matches!(
            seen.last(),
            Some(SessionEvent::Ended(SessionEnd::Failed(
                SessionError::Media(MediaError::Idle(IdleReason::Error))
            )))
        ),
        "second refusal: {seen:?}"
    );
    device.join();
}

// covers: C86
#[test]
fn errors_close_together_after_a_minute_of_healthy_play_keep_recovering() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let clock = fake_clock(&mut session);
    *clock.lock().expect("clock") += ReconnectPacer::HEALTHY;
    for media_session_id in [1, 2, 3] {
        device.send(Command::Send(media_status(
            "transport-1",
            0,
            media_session_id,
            "IDLE",
            Some("ERROR"),
        )));
        let seen = run_until(&mut session, Duration::from_secs(15), |event| {
            matches!(
                event,
                SessionEvent::Recovered { .. } | SessionEvent::Ended(_)
            )
        });
        assert!(
            seen.iter()
                .any(|event| matches!(event, SessionEvent::Recovered { .. })),
            "ERROR {media_session_id}: {seen:?}"
        );
    }
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C81, C82
#[test]
fn a_dead_channel_reconnects_and_reuses_or_relaunches_the_app() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);

    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovering(_)))
    );
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: false })),
        "{seen:?}"
    );
    assert_eq!(device.connection_count(), 2);
    // Two receiver GET_STATUS, one per connect, and the media one.
    assert!(device.wait_for_count("GET_STATUS", 3, Duration::from_secs(2)));
    let statuses = device.payloads(NS_MEDIA, "GET_STATUS");
    assert_eq!(statuses.len(), 1, "media GET_STATUS after the reconnect");
    // Naming our own session would hide another sender's (C81).
    assert_eq!(statuses[0].get("mediaSessionId"), None, "asks for all");
    let connects: Vec<String> = device
        .received()
        .into_iter()
        .filter(|(_, ns, payload)| ns == NS_CONNECTION && payload["type"] == "CONNECT")
        .map(|(destination, _, _)| destination)
        .collect();
    assert_eq!(
        connects,
        [PLATFORM, "transport-1", PLATFORM, "transport-1"],
        "the app's virtual connection again"
    );
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 1);
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1);

    // CLOSE from the platform is a dead channel too.
    device.send(Command::Send(json_message(
        PLATFORM,
        "sender-0",
        NS_CONNECTION,
        json!({"type": "CLOSE"}),
    )));
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { relaunched: false })
    });
    assert_eq!(device.connection_count(), 3);

    // The app vanished meanwhile: launch and load again.
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    run_until(&mut session, Duration::from_secs(15), |event| {
        matches!(event, SessionEvent::Recovered { relaunched: true })
    });
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 2);
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    assert_eq!(session.app().transport_id, "transport-2");
    session.stop();
    device.join();
}

// covers: C36, C81
#[test]
fn a_volume_write_that_fails_starts_the_recovery() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume_interval(Duration::ZERO);
    device.send(Command::DropConnection);
    assert!(device.wait_for_hangup(HANG_GUARD));
    // The first write into the closed connection may still succeed; a write
    // that failed leaves a channel that takes no more levels.
    let until = Instant::now() + HANG_GUARD;
    let mut level = 0.5;
    while session.set_volume(level).is_ok() {
        assert!(Instant::now() < until, "no write failed");
        level += 0.001;
        thread::sleep(Duration::from_millis(5));
    }
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    session.stop();
    device.join();
}

// covers: C70, C81
#[test]
fn a_level_refused_after_a_failed_write_is_the_one_the_recovery_sends() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume_interval(Duration::ZERO);
    let asked = AskedVolume::default();
    session.set_asked_volume(Arc::clone(&asked));
    device.send(Command::DropConnection);
    assert!(device.wait_for_hangup(HANG_GUARD));
    let mut level = 0.5;
    for _ in 0..20 {
        level += 0.01;
        let ask = new_volume_ask();
        asked.lock().expect("asked").level = Some((ask, level));
        let _ = session.ask_volume(ask, level);
        thread::sleep(Duration::from_millis(5));
    }
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    session.run_for(Duration::from_millis(500));
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME");
    assert_eq!(
        sent.last()
            .map(|payload| payload["volume"]["level"].clone()),
        Some(json!(level)),
        "{sent:?}"
    );
    session.stop();
    device.join();
}

// covers: C81
#[test]
fn a_channel_that_dies_during_the_load_after_a_relaunch_reconnects_again() {
    let device = FakeDevice::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::Drop],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(20), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    let recoveries = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::Recovering(_)))
        .count();
    assert_eq!(recoveries, 2, "{seen:?}");
    assert!(!session.is_ended(), "{seen:?}");
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 2);
    session.stop();
    device.join();
}

// A receiver just restarted can leave the first LAUNCH unanswered; C81's
// sender never gives up on its own, so the speaker must come back.
// covers: C81
#[test]
fn a_receiver_that_restarts_and_misses_the_first_launch_still_comes_back() {
    let device = FakeDevice::start(Behavior {
        apps: vec![app(DEFAULT_MEDIA_RECEIVER, "kept", "kept-transport")],
        on_launch: OnLaunch::IgnoreOnce,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    assert_eq!(
        count(&device, NS_RECEIVER, "LAUNCH"),
        0,
        "the running app is reused"
    );
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(45), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: true })),
        "{seen:?}"
    );
    assert!(!session.is_ended(), "{seen:?}");
    session.stop();
    device.join();
}

// covers: C81
#[test]
fn a_load_left_unanswered_after_a_relaunch_is_tried_again() {
    let device = FakeDevice::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::Ignore],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(45), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    assert!(!session.is_ended(), "{seen:?}");
    session.stop();
    device.join();
}

/// Restarts the device at `level` and `muted` with its app gone, and runs
/// the session to the relaunch; returns the events and the `SET_VOLUME`
/// payloads sent after the restart.
fn relaunch_at(
    device: &FakeDevice,
    session: &mut CastSession,
    level: f64,
    muted: bool,
) -> (Vec<SessionEvent>, Vec<Value>) {
    let sent_before = device.payloads(NS_RECEIVER, "SET_VOLUME").len();
    device.send(Command::SetVolume(level, muted));
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    let mut seen = run_until(session, Duration::from_secs(15), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            seen.push(event);
        }
    }
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME")[sent_before..].to_vec();
    (seen, sent)
}

// covers: C81, C104
#[test]
fn a_relaunch_louder_than_before_the_outage_is_set_back_and_our_mute_sent_again() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_muted(true).expect("mute");
    run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, _) if volume.muted),
    );
    let (seen, sent) = relaunch_at(&device, &mut session, 0.9, false);
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: true })),
        "{seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level > 0.5)),
        "the louder level is no change of the own level: {seen:?}"
    );
    assert!(
        sent.iter()
            .any(|payload| payload["volume"]["level"] == json!(0.4)),
        "{sent:?}"
    );
    assert!(
        sent.iter()
            .any(|payload| payload["volume"]["muted"] == json!(true)),
        "{sent:?}"
    );
    session.stop();
    device.join();
}

// covers: C81, C104
#[test]
fn a_relaunch_quieter_than_before_the_outage_is_followed() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let (seen, sent) = relaunch_at(&device, &mut session, 0.0, true);
    assert!(
        seen.iter().any(|event| matches!(
            event,
            SessionEvent::Volume(volume, _) if volume.level == 0.0 && volume.muted
        )),
        "{seen:?}"
    );
    assert!(sent.is_empty(), "{sent:?}");
    session.stop();
    device.join();
}

// covers: C81, C105
#[test]
fn a_level_set_during_the_outage_is_sent_even_when_the_relaunch_is_quieter() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let sent_before = device.payloads(NS_RECEIVER, "SET_VOLUME").len();
    device.send(Command::SetVolume(0.2, false));
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    assert!(device.wait_for_hangup(HANG_GUARD));
    let _ = session.set_volume(0.7);
    let seen = run_until(&mut session, Duration::from_secs(15), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    session.run_for(Duration::from_secs(1));
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME")[sent_before..].to_vec();
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level < 0.5)),
        "the quieter level is no change of the own level: {seen:?}"
    );
    assert_eq!(
        sent.last()
            .map(|payload| payload["volume"]["level"].clone()),
        Some(json!(0.7)),
        "{sent:?}"
    );
    session.stop();
    device.join();
}

// covers: C81, C104
#[test]
fn at_zone_0_a_relaunch_at_any_level_is_sent_0() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume(0.0).expect("sent");
    run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, _) if volume.level == 0.0),
    );
    let (seen, sent) = relaunch_at(&device, &mut session, 0.6, false);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level > 0.0)),
        "{seen:?}"
    );
    assert!(
        sent.iter()
            .any(|payload| payload["volume"]["level"] == json!(0.0)),
        "{sent:?}"
    );
    session.stop();
    device.join();
}

// covers: C43, C81
#[test]
fn a_takeover_during_a_reload_ends_as_taken_over() {
    let device = FakeDevice::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::TakeOver],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "IDLE",
        Some("FINISHED"),
    )));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::TakenOver))),
        "{seen:?}"
    );
    device.join();
}

// covers: C81
#[test]
fn after_a_drop_only_an_idle_device_is_relaunched_on() {
    let other_app = json!({"appId": "233637DE", "sessionId": "other-1", "transportId": "other-1"});
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::SetApps(vec![other_app]));
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(
            event,
            SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
        )
    });
    assert!(seen.iter().any(ended_in_use), "{seen:?}");
    assert_eq!(
        count(&device, NS_RECEIVER, "LAUNCH"),
        1,
        "no LAUNCH after the drop"
    );
    device.join();

    let backdrop = json!({
        "appId": "E8C28D3C", "sessionId": "idle-1", "transportId": "idle-1", "isIdleScreen": true,
    });
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::SetApps(vec![backdrop]));
    device.send(Command::DropConnection);
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { relaunched: true })
    });
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 2);
    session.stop();
    device.join();
}

// covers: C18, C111
#[test]
fn a_device_that_moves_during_recovery_is_reconnected_at_its_new_address() {
    let device = FakeDevice::start(Behavior::default());
    let moved = FakeDevice::start(Behavior::default());
    let records = GroupRecords::new(vec![device.address]);
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let config = SessionConfig {
        records: Some(records.clone()),
        ..config(&device)
    };
    let selected = Arc::new(AtomicBool::new(true));
    let deselect = Arc::clone(&selected);
    let mut session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    assert_eq!(records.get().reached, Some(device.address));
    move_records(&records, moved.address);
    device.join();
    // Retries at the old address would hold the session forever.
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(15));
        deselect.store(false, Ordering::SeqCst);
    });
    let seen = run_until(&mut session, Duration::from_secs(20), |event| {
        matches!(
            event,
            SessionEvent::Recovered { .. } | SessionEvent::Ended(_)
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: true })),
        "{seen:?}"
    );
    assert_eq!(moved.connection_count(), 1);
    assert_eq!(records.get().reached, Some(moved.address));
    assert!(!moved.fetches().is_empty(), "the new address is served");
    session.stop();
    moved.join();
}

static NAMED: Mutex<Option<SocketAddr>> = Mutex::new(None);

// covers: C18, C111
#[test]
fn a_device_typed_as_a_host_name_is_looked_up_again_at_every_connect() {
    let device = FakeDevice::start(Behavior::default());
    let moved = FakeDevice::start(Behavior::default());
    // Nothing listens on port 1.
    let typed = SocketAddr::from(([127, 0, 0, 1], 1));
    let mut list = DeviceList::new();
    list.add_manual(typed);
    list.set_host_name(typed, "speaker.local", |_, _| {
        Ok(NAMED.lock().unwrap().expect("set"))
    });
    *NAMED.lock().unwrap() = Some(device.address);
    let key = DeviceKey::Manual(typed);
    let records = GroupRecords::new(vec![typed]);
    list.follow(key, &records);
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let config = SessionConfig {
        addresses: vec![typed],
        records: Some(records.clone()),
        ..config(&device)
    };
    let selected = Arc::new(AtomicBool::new(true));
    let mut session = CastSession::start(config, reader, selected, |error, _| {
        panic!("went to the old address: {error}")
    })
    .expect("plays");
    list.follow(key, &records);
    let now_at = |list: &DeviceList, key| list.get(key).expect("listed").addresses.clone();
    assert_eq!(now_at(&list, key), [device.address]);

    let fullname = "A._googlecast._tcp.local.".to_owned();
    list.set_in_session(key, true);
    list.apply(BrowseEvent::Resolved(ServiceRecord {
        fullname: fullname.clone(),
        port: device.address.port(),
        txt: vec![b"id=3f2a8c41d27e4b8f9a06c1d5e7f80b12".to_vec()],
        addresses: vec![device.address.ip()],
    }));
    let key = list.entries()[0].key;
    assert!(matches!(key, DeviceKey::Id(_)), "{key:?}");
    list.follow(key, &records);
    list.apply(BrowseEvent::Removed { fullname });
    list.follow(key, &records);
    *NAMED.lock().unwrap() = Some(typed);
    device.join();
    // The session reconnects until the name leads somewhere again.
    let (named, new_address) = (records.clone(), moved.address);
    let host = thread::spawn(move || {
        for _ in 0..400 {
            list.follow(key, &named);
            if now_at(&list, key) == [typed] {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let left = now_at(&list, key);
        *NAMED.lock().unwrap() = Some(new_address);
        (list, left)
    });
    run_until(&mut session, Duration::from_secs(20), |event| {
        matches!(event, SessionEvent::Recovered { relaunched: true })
    });
    let (mut list, left) = host.join().expect("the host's side");
    assert_eq!(
        left,
        [typed],
        "not where it last connected, which its name has left"
    );
    list.follow(key, &records);
    assert_eq!(now_at(&list, key), [moved.address]);
    assert_eq!(moved.connection_count(), 1);
    session.stop();
    moved.join();
}

// covers: C18, C88
#[test]
fn a_deselect_never_waits_for_a_host_name() {
    let typed = SocketAddr::from(([127, 0, 0, 1], 1));
    let mut list = DeviceList::new();
    list.add_manual(typed);
    list.set_host_name(typed, "speaker.local", |_, _| {
        thread::sleep(Duration::from_secs(30));
        Err(std::io::ErrorKind::NotFound.into())
    });
    let records = GroupRecords::new(vec![typed]);
    list.follow(DeviceKey::Manual(typed), &records);
    let (_writer, reader) = audio_ring(48_000);
    let config = SessionConfig {
        addresses: vec![typed],
        format: StreamFormat::wav(48_000).expect("rate"),
        metadata: Metadata::default(),
        artwork: None,
        group: None,
        records: Some(records),
        fingerprints: None,
        auth: None,
    };
    let selected = Arc::new(AtomicBool::new(true));
    let deselect = Arc::clone(&selected);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        deselect.store(false, Ordering::SeqCst);
    });
    let started = Instant::now();
    assert!(CastSession::start(config, reader, selected, |_, _| {}).is_err());
    assert!(started.elapsed() < Duration::from_secs(3));
}

// A record can name any address; only the channel's peer is the device.
// covers: C115
#[test]
fn the_stream_server_answers_the_address_the_channel_connected_to_whatever_the_records_say() {
    let device = FakeDevice::start(Behavior::default());
    let records = GroupRecords::new(vec![device.address]);
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let config = SessionConfig {
        records: Some(records.clone()),
        ..config(&device)
    };
    let selected = Arc::new(AtomicBool::new(true));
    let session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    move_records(
        &records,
        SocketAddr::new(IpAddr::from([127, 0, 0, 2]), device.address.port()),
    );
    let (address, path) = http::split_url(session.stream_url()).expect("url");
    let request = format!("HEAD {path} HTTP/1.1\r\nHost: x\r\n\r\n");
    let mut fetch = http::request(address, &request).expect("connects");
    let (head, _) = http::read_response(&mut fetch, Duration::ZERO);
    assert_eq!(http::status(&head), 200, "{head}");
    session.stop();
    device.join();
}

// covers: C80
#[test]
fn connect_retries_wait_1_s_then_double_while_the_device_stays_selected() {
    // Port 0 fails on our own side outside Linux (C80); nothing listens on port 1.
    let closed = SocketAddr::from(([127, 0, 0, 1], 1));
    let selected = AtomicBool::new(true);
    let mut waits = Vec::new();
    let started = Instant::now();
    let mut attempts_at = Vec::new();
    let result = connect_retrying(&[closed], &selected, None, |error, wait| {
        assert!(matches!(error, ConnectError::Tcp { .. }), "{error}");
        assert!(
            error.to_string().contains(&closed.to_string()),
            "says its cause"
        );
        attempts_at.push(started.elapsed());
        waits.push(wait);
        if waits.len() == 3 {
            selected.store(false, Ordering::SeqCst);
        }
    });
    assert!(result.is_err(), "deselected ends the retries");
    assert_eq!(
        waits,
        [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4)
        ]
    );
    let gap = attempts_at[1] - attempts_at[0];
    assert!(gap >= Duration::from_secs(1), "{gap:?}");
    let gap = attempts_at[2] - attempts_at[1];
    assert!(gap >= Duration::from_secs(2), "{gap:?}");
}

// covers: C87
#[test]
fn stop_sends_media_stop_then_receiver_stop_then_closes_and_ends_the_stream() {
    let device = FakeDevice::start(Behavior::default());
    let (session, _feed) = start(&device);
    let url = session.stream_url().to_owned();
    session.stop();
    // The frames are written once stop returns; when the fake device reads
    // them is up to the scheduler of a busy test machine.
    assert!(device.wait_for_hangup(HANG_GUARD));
    let tail: Vec<(String, String, Value)> = device
        .received()
        .into_iter()
        .filter(|(_, _, payload)| payload["type"] == "STOP" || payload["type"] == "CLOSE")
        .collect();
    let order: Vec<(&str, &str, &str)> = tail
        .iter()
        .map(|(destination, ns, payload)| {
            (
                destination.as_str(),
                ns.as_str(),
                payload["type"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            ("transport-1", NS_MEDIA, "STOP"),
            (PLATFORM, NS_RECEIVER, "STOP"),
            ("transport-1", NS_CONNECTION, "CLOSE"),
            (PLATFORM, NS_CONNECTION, "CLOSE"),
        ]
    );
    assert_eq!(tail[0].2["mediaSessionId"], 1);
    assert_eq!(tail[1].2["sessionId"], "session-1");
    let (address, path) = http::split_url(&url).expect("url");
    if let Ok(mut stream) = http::request(address, &format!("GET {path} HTTP/1.1\r\n\r\n")) {
        let (head, _) = http::read_response(&mut stream, Duration::ZERO);
        assert_ne!(http::status(&head), 200, "the listener is closed");
    }
    device.join();

    // Silent replies hold each step 2 s at most; the stream still ends.
    let device = FakeDevice::start(Behavior {
        answer_media_stop: false,
        answer_stop: false,
        ..Behavior::default()
    });
    let (session, _feed) = start(&device);
    let started = Instant::now();
    session.stop();
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(3900), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(5500), "{elapsed:?}");
    assert!(device.wait_for_hangup(HANG_GUARD));
    assert_eq!(count(&device, NS_CONNECTION, "CLOSE"), 2);
    let until = Instant::now() + HANG_GUARD;
    while Instant::now() < until && !device.fetches()[0].ended {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(device.fetches()[0].ended, "the stream response ended");
    device.join();
}

// covers: C88
#[test]
fn quit_tears_down_within_3_s_even_when_the_device_is_silent() {
    let device = FakeDevice::start(Behavior {
        answer_media_stop: false,
        answer_stop: false,
        ..Behavior::default()
    });
    let (session, _feed) = start(&device);
    let started = Instant::now();
    session.quit();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(3500), "{elapsed:?}");
    assert!(device.wait_for_hangup(HANG_GUARD));
    assert!(device.types().iter().any(|kind| kind == "STOP"));
    device.join();
}

// covers: C54, C78, C79
#[test]
fn diagnostics_count_drift_and_resync_is_only_the_users() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let seen = run_until(&mut session, Duration::from_secs(3), |event| {
        matches!(event, SessionEvent::Diagnostics(_))
    });
    let first = diagnostics(&seen).expect("diagnostics");
    assert!(first.sent > Duration::from_millis(300), "{first:?}");
    assert_eq!(first.current_time, Some(0.0));
    assert_eq!(
        first.player_state,
        Some(audiosync_cast::media::PlayerState::Playing)
    );
    assert_eq!(first.rebuffers, 0);
    // A starved pump may drop audio before the first line; the offer follows that drift.
    assert_eq!(
        first.resync_offered,
        first.drift > Duration::from_millis(250),
        "{first:?}"
    );

    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    run_until(&mut session, Duration::from_secs(3), |event| {
        matches!(event, SessionEvent::Rebuffering)
    });
    session.run_for(Duration::from_millis(400));
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PLAYING",
        None,
    )));
    let seen = run_until(
        &mut session,
        Duration::from_secs(4),
        |event| matches!(event, SessionEvent::Diagnostics(d) if d.rebuffers == 1 && d.resync_offered),
    );
    let after = diagnostics(&seen).expect("diagnostics");
    assert!(
        after.drift > first.drift + Duration::from_millis(250),
        "{first:?} {after:?}"
    );

    session.set_metadata(Metadata {
        title: Some("Second".to_owned()),
        ..Metadata::default()
    });
    session.run_for(Duration::from_millis(500));
    assert_eq!(
        count(&device, NS_MEDIA, "LOAD"),
        1,
        "no automatic restart and no reload for metadata"
    );

    session.resync().expect("the user's Resync plays again");
    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert_eq!(loads.len(), 2);
    assert_eq!(loads[1]["media"]["metadata"]["title"], "Second");
    assert_eq!(
        loads[1]["media"]["contentId"],
        loads[0]["media"]["contentId"]
    );
    let fresh = session.diagnostics();
    assert_eq!(fresh.rebuffers, 0);
    assert!(fresh.drift < Duration::from_millis(250));
    session.stop();
    device.join();
}

// A Nest group answers each LOAD with PLAYING, BUFFERING about 0.5 s later, then PLAYING.
// covers: C51, C79
#[test]
fn the_start_up_buffering_after_a_load_is_neither_a_dry_run_nor_drift() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    session.run_for(Duration::from_millis(400));
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PLAYING",
        None,
    )));
    let mut seen = Vec::new();
    for _ in 0..2 {
        seen.extend(run_until(&mut session, Duration::from_secs(3), |event| {
            matches!(event, SessionEvent::Diagnostics(_))
        }));
    }
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Rebuffering)),
        "{seen:?}"
    );
    let after = diagnostics(&seen).expect("diagnostics");
    assert_eq!(after.rebuffers, 0, "{after:?}");
    // A feed starved of the CPU drops frames of its own, which are drift too.
    let dropped = Duration::from_secs_f64(after.frames_dropped as f64 / 48_000.0);
    assert_eq!(after.drift, dropped, "no stall in the drift: {after:?}");
    let late = Duration::from_millis(feed.late_ms.load(Ordering::SeqCst));
    assert!(
        dropped < late + Duration::from_millis(400),
        "the feed was late for {late:?}: {after:?}"
    );
    session.stop();
    device.join();
}

// covers: C51, C79
#[test]
fn a_buffering_that_starts_in_the_start_up_window_and_lasts_counts_from_its_start() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.run_for(Duration::from_millis(500));
    // The position poll's answers say BUFFERING too, or the first one would
    // end the stall early.
    device.send(Command::Buffering(true));
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    let sent = Instant::now();
    let mut seen = Vec::new();
    // The status reaches the session late on a slow runner, so the stall is
    // timed from the first step that shows it, not from the send.
    let mut shown = None;
    while shown.is_none_or(|at: Instant| at.elapsed() < Duration::from_secs(4)) {
        session.run_for(Duration::from_millis(10));
        seen.extend(std::iter::from_fn(|| session.poll_event()));
        if shown.is_none()
            && session.diagnostics().player_state
                == Some(audiosync_cast::media::PlayerState::Buffering)
        {
            shown = Some(Instant::now());
        }
        assert!(sent.elapsed() < Duration::from_secs(30), "{seen:?}");
    }
    let dry = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::Rebuffering))
        .count();
    assert_eq!(dry, 1, "{seen:?}");
    // Counted from its start, the drift is at least the time since it showed;
    // counted from 1 s later it would be about 1 s short of that.
    let lasted = shown.expect("buffering shown").elapsed();
    let now = session.diagnostics();
    assert_eq!(now.rebuffers, 1, "{now:?}");
    assert!(now.drift >= lasted, "{now:?} after {lasted:?}");
    session.stop();
    device.join();
}

// covers: C52, C78
#[test]
fn underrun_silence_counts_from_the_latest_load() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, feed) = start(&device);
    // The host's input stops: the stream carries silence from then on.
    drop(feed);
    session.run_for(Duration::from_millis(1_000));
    let before = session.diagnostics();
    assert!(before.underrun_frames > 0, "{before:?}");
    session.resync().expect("the user's Resync plays again");
    let fresh = session.diagnostics();
    assert!(
        fresh.underrun_frames < before.underrun_frames,
        "{fresh:?} after {before:?}"
    );
    session.stop();
    device.join();
}

// covers: C113
#[test]
fn a_pause_on_the_device_loads_nothing_and_its_play_starts_at_the_newest_audio() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PAUSED",
        None,
    )));
    run_until(&mut session, Duration::from_secs(3), |event| {
        matches!(event, SessionEvent::Paused)
    });
    session.run_for(Duration::from_millis(500));
    while session.poll_event().is_some() {}
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1, "a pause loads nothing");

    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PLAYING",
        None,
    )));
    run_until(&mut session, Duration::from_secs(5), |event| {
        matches!(event, SessionEvent::Playing)
    });
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2, "the play loads again");
    assert_eq!(device.fetches().len(), 2, "from a new fetch at the newest");
    session.run_for(Duration::from_millis(500));
    assert_eq!(
        count(&device, NS_MEDIA, "LOAD"),
        2,
        "the reload's own PLAYING loads nothing"
    );
    session.stop();
    device.join();
}

// covers: C81, C113
#[test]
fn a_reconnect_while_the_device_stays_paused_reports_the_pause_again() {
    let device = FakeDevice::start(Behavior {
        on_media_status: OnMediaStatus::Paused,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PAUSED",
        None,
    )));
    run_until(&mut session, Duration::from_secs(3), |event| {
        matches!(event, SessionEvent::Paused)
    });

    device.send(Command::DropConnection);
    let mut seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    session.run_for(Duration::from_millis(500));
    seen.extend(std::iter::from_fn(|| session.poll_event()));
    let after: Vec<_> = seen
        .iter()
        .skip_while(|event| !matches!(event, SessionEvent::Recovered { .. }))
        .collect();
    assert!(
        matches!(
            after[..],
            [
                SessionEvent::Recovered { relaunched: false },
                SessionEvent::Paused,
                ..
            ]
        ),
        "{seen:?}"
    );
    assert_eq!(
        count(&device, NS_MEDIA, "LOAD"),
        1,
        "still paused, no reload"
    );
    session.stop();
    device.join();
}

/// Runs `session` until the device got `loads` `LOAD` messages, up to
/// `limit`; returns whether it did.
fn run_until_loads(
    session: &mut CastSession,
    device: &FakeDevice,
    loads: usize,
    limit: Duration,
) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        if count(device, NS_MEDIA, "LOAD") >= loads {
            return true;
        }
    }
    false
}

// covers: C143
#[test]
fn a_device_that_stops_playing_but_keeps_reading_is_loaded_again_once_per_spacing() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // C143's rule scaled down: the fault's 34 s stand-still becomes 2 s.
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(1),
        margin: Duration::from_secs(1),
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    });
    assert!(
        !run_until_loads(&mut session, &device, 2, Duration::from_millis(2500)),
        "a device that plays along is left alone"
    );

    device.send(Command::HoldPosition);
    assert!(
        run_until_loads(&mut session, &device, 2, Duration::from_secs(6)),
        "a device whose position stands still while it reads is loaded again"
    );
    device.send(Command::ReleasePosition);
    run_until(&mut session, Duration::from_secs(5), |event| {
        matches!(event, SessionEvent::Playing)
    });
    assert_eq!(device.fetches().len(), 2, "from a new fetch at the newest");

    device.send(Command::HoldPosition);
    assert!(
        !run_until_loads(&mut session, &device, 3, Duration::from_secs(3)),
        "no second reload for lag within the spacing"
    );
    session.stop();
    device.join();
}

// covers: C143
#[test]
fn diagnostics_carry_the_devices_raw_position_and_the_lag_baseline() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(1),
        margin: Duration::from_secs(60),
        ..LagRule::default()
    });
    session.run_for(Duration::from_millis(2500));
    device.send(Command::HoldPosition);
    session.run_for(Duration::from_millis(300));
    while session.poll_event().is_some() {}
    let mut held = Vec::new();
    run_until(&mut session, Duration::from_secs(5), |event| {
        if let SessionEvent::Diagnostics(diagnostics) = event {
            held.push(diagnostics.clone());
        }
        held.len() >= 2
    });
    let (first, last) = (&held[0], &held[1]);
    assert!(first.current_time.is_some_and(|time| time > 0.0));
    // The fake device derives its held position from Instant arithmetic, so two reports differ by ~1e-7 s.
    let (a, b) = (
        first.current_time.unwrap(),
        last.current_time.unwrap_or(f64::NAN),
    );
    assert!(
        (a - b).abs() < 0.001,
        "the position as the device reported it, not moved on by the sender: {a} vs {b}"
    );
    assert!(last.receiver_lag > first.receiver_lag, "{held:?}");
    assert!(
        last.status_age
            .is_some_and(|age| age < Duration::from_millis(500)),
        "each poll refreshes the status: {last:?}"
    );
    assert!(last.lag_baseline.is_some(), "{last:?}");
    assert_eq!(last.idle_reason, None);
    session.stop();
    device.join();
}

// covers: C143
#[test]
fn a_device_whose_position_never_moves_is_never_loaded_again_for_lag() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(1),
        margin: Duration::from_secs(1),
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    });
    // A device whose currentTime stays put from the start says nothing of
    // its lag.
    device.send(Command::HoldPosition);
    assert!(
        !run_until_loads(&mut session, &device, 2, Duration::from_secs(4)),
        "no reload for a position that never moved"
    );
    session.stop();
    device.join();
}

/// C143's rule scaled down: spacing 3 s growing to 8 s. The fake stands
/// still 1.5 s after a `LOAD`, inside the first spacing, so such a reload
/// did not hold.
fn growing_lag_rule() -> LagRule {
    LagRule {
        poll: Duration::from_millis(50),
        settle: Duration::from_millis(400),
        margin: Duration::from_millis(300),
        spacing: Duration::from_secs(3),
        max_spacing: Duration::from_secs(8),
        ..LagRule::default()
    }
}

/// Lets the device play from its latest `LOAD` long enough for a baseline
/// (its position moves 1 s after the `LOAD`), then holds its position until the next `LOAD`; returns when it came,
/// on the device's clock, so a late test loop does not stretch the gaps.
fn stand_still_until_reload(session: &mut CastSession, device: &FakeDevice) -> Instant {
    let loads = count(device, NS_MEDIA, "LOAD");
    session.run_for(Duration::from_millis(1500));
    device.send(Command::HoldPosition);
    assert!(
        run_until_loads(session, device, loads + 1, Duration::from_secs(25)),
        "a device that stands still is loaded again"
    );
    *device.load_times().last().expect("a load")
}

/// Runs the session for `duration`; returns whether the device's lag passed
/// `margin` over its baseline.
fn lag_passes(session: &mut CastSession, margin: Duration, duration: Duration) -> bool {
    let until = Instant::now() + duration;
    let mut passed = false;
    while Instant::now() < until {
        // Shorter than the poll, so no status goes unseen between two looks.
        session.run_for(Duration::from_millis(10));
        let now = session.diagnostics();
        passed |= now
            .receiver_lag
            .zip(now.lag_baseline)
            .is_some_and(|(lag, baseline)| lag > baseline + margin);
    }
    passed
}

/// As [`stand_still_until_reload`]; returns the spacing that reload kept to.
fn spacing_of_the_next_reload(session: &mut CastSession, device: &FakeDevice) -> Duration {
    stand_still_until_reload(session, device);
    std::iter::from_fn(|| session.poll_event())
        .filter_map(|event| match event {
            SessionEvent::LagReload { spacing, .. } => Some(spacing),
            _ => None,
        })
        .last()
        .expect("a reload for lag")
}

// covers: C143
#[test]
fn a_device_that_stays_stuck_is_loaded_again_at_a_doubling_spacing_up_to_its_cap() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(growing_lag_rule());
    let mut last = stand_still_until_reload(&mut session, &device);
    for expected in [6.0, 8.0, 8.0] {
        let at = stand_still_until_reload(&mut session, &device);
        let gap = at.duration_since(last).as_secs_f64();
        assert!(
            gap >= expected * 0.95 && gap < expected + 2.0,
            "a gap of {gap:.2} s where {expected} s was due"
        );
        last = at;
    }
    session.stop();
    device.join();
}

// covers: C143
#[test]
fn a_device_whose_reload_held_gets_the_first_spacing_again() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // A host that freezes the process for 350 ms puts the lag past the scaled
    // 300 ms margin: that reload did not hold, and the wait rightly grows.
    let margin = Duration::from_millis(750);
    session.set_lag_rule(LagRule {
        margin,
        ..growing_lag_rule()
    });
    let first = growing_lag_rule().spacing;
    let grown = (0..5).any(|_| spacing_of_the_next_reload(&mut session, &device) > first);
    assert!(grown, "no reload that did not hold lengthened the wait");
    // The LOAD ended the hold: the device plays along past the first
    // spacing, so that reload held, unless the host froze it past the margin.
    let held = (0..5).any(|_| {
        let passed = lag_passes(&mut session, margin, Duration::from_millis(3500));
        let spacing = spacing_of_the_next_reload(&mut session, &device);
        assert!(
            spacing == first || passed,
            "after a reload that held the wait is the first {first:?} again, not {spacing:?}"
        );
        spacing == first
    });
    assert!(
        held,
        "the host put the lag past the margin after each reload"
    );
    session.stop();
    device.join();
}

// covers: C143
#[test]
fn a_resync_by_the_user_starts_the_wait_and_clears_the_doublings() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(growing_lag_rule());
    stand_still_until_reload(&mut session, &device);
    stand_still_until_reload(&mut session, &device);
    session.resync().expect("resync");
    let resynced = *device.load_times().last().expect("the Resync's load");
    let gap = stand_still_until_reload(&mut session, &device).duration_since(resynced);
    assert!(
        gap >= Duration::from_millis(2850) && gap < Duration::from_millis(4500),
        "the first 3 s after the user's Resync, not the 6 s the doubling had reached: {gap:?}"
    );
    session.stop();
    device.join();
}

// covers: C143
#[test]
fn a_stand_still_soon_after_playing_is_loaded_again_once_the_device_plays_on() {
    // The fake's position starts 1 s after its LOAD: it plays 0.5 s, less
    // than the 1 s of movement the baseline waits for, then stands still
    // for 3 s (the field's 34 s at this scale is 7 s; 3 s is enough). The
    // device times it, so a late host cannot let the baseline in first.
    let device = FakeDevice::start(Behavior {
        hold_position: Some((0.5, Duration::from_secs(3))),
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    // C143 scaled down 5x: settle 2 s (so 1 s of position before the
    // baseline counts), margin 1 s. The fake's usual lag is its 1 s
    // startup buffer.
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(2),
        margin: Duration::from_secs(1),
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    });
    // A host that runs the session late, as busy macOS runners do: its
    // first poll comes after the stand-still began.
    thread::sleep(Duration::from_secs(2));
    let mut lag_reloads = 0;
    let mut last = None;
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until && count(&device, NS_MEDIA, "LOAD") < 2 {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            match event {
                SessionEvent::LagReload { .. } => lag_reloads += 1,
                SessionEvent::Diagnostics(diagnostics) => last = Some(diagnostics),
                _ => {}
            }
        }
    }
    let loaded = count(&device, NS_MEDIA, "LOAD");
    let loads = device.load_times();
    session.stop();
    device.join();
    assert!(
        loaded >= 2 && lag_reloads == 1,
        "the device plays ~3 s later than it started, yet it is never loaded again \
         ({loaded} LOADs, {lag_reloads} lag reloads); last diagnostics: {last:?}"
    );
    // Its position stood still until 4.5 s after the first LOAD.
    assert!(
        loads[1].duration_since(loads[0]) >= Duration::from_millis(4500),
        "loaded again during the stand-still, {:?} after the first LOAD",
        loads[1].duration_since(loads[0])
    );
}

// covers: C143
#[test]
fn a_playing_position_above_the_polls_still_lets_a_stand_still_bring_a_reload() {
    // A stale PLAYING position of 1.5; the polls start near 0, play 0.2 s
    // and stand still for 3 s.
    let device = FakeDevice::start(Behavior {
        hold_position: Some((0.2, Duration::from_secs(3))),
        playing_position: 1.5,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(2),
        margin: Duration::from_secs(1),
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    });
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until && count(&device, NS_MEDIA, "LOAD") < 2 {
        session.run_for(Duration::from_millis(50));
    }
    let reloaded = count(&device, NS_MEDIA, "LOAD");
    session.stop();
    device.join();
    assert_eq!(reloaded, 2, "a stand-still after a stale PLAYING position");
}

// covers: C143
#[test]
fn a_device_that_ran_dry_and_buffered_back_to_its_usual_lag_is_not_loaded_again() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // C143 scaled down: the fake's usual lag is its 1 s startup buffer, the
    // margin half of it (a real device that buffers 7 s against 3 s).
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(1),
        margin: Duration::from_millis(500),
        // The dry baseline sits a steady 0.9 s under the usual lag; a pump
        // catch-up burst under load lasts well under this.
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    });
    session.run_for(Duration::from_secs(3));
    let usual = session.diagnostics().receiver_lag.expect("a lag");
    assert!(
        count(&device, NS_MEDIA, "LOAD") == 1,
        "no reload while it plays along"
    );
    // The device stopped getting audio long enough to play out its buffer:
    // its BUFFERING status names the position it ran dry at, 0.1 s short of
    // all it was sent. Its next statuses are at its usual lag again.
    let sent = session.diagnostics().sent.as_secs_f64();
    device.send(Command::Send(json_message(
        "transport-1",
        "*",
        NS_MEDIA,
        json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [{
            "mediaSessionId": 1,
            "playerState": "BUFFERING",
            "currentTime": sent - 0.1,
        }]}),
    )));
    let mut lag_reloads = Vec::new();
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            if let SessionEvent::LagReload { lag, baseline, .. } = event {
                lag_reloads.push((lag, baseline));
            }
        }
    }
    let loaded = count(&device, NS_MEDIA, "LOAD");
    session.stop();
    device.join();
    assert!(
        loaded == 1 && lag_reloads.is_empty(),
        "a device back at its usual lag of {usual:?} was loaded again: {loaded} LOADs, \
         lag reloads (lag, baseline) {lag_reloads:?}"
    );
}

// covers: C143
#[test]
fn a_wifi_drop_before_the_baseline_does_not_count_the_audio_never_sent_as_a_stand_still() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // The margin holds the sender's 2 s queue the drop loses plus 0.5 s; the
    // audio the fake's socket held is added after the cut. The settle
    // outlasts the drop, so the first baseline comes after it.
    let rule = LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(12),
        margin: Duration::from_millis(2500),
        spacing: Duration::from_secs(60),
        ..LagRule::default()
    };
    session.set_lag_rule(rule);
    session.run_for(Duration::from_secs(2));
    // The device reads nothing for 8 s and stands still once its 1 s
    // buffer is played: the sender drops what its queue cannot hold.
    device.stream_cut.store(true, Ordering::SeqCst);
    session.run_for(Duration::from_secs(1));
    device.send(Command::HoldPosition);
    session.run_for(Duration::from_secs(7));
    device.stream_cut.store(false, Ordering::SeqCst);
    device.send(Command::ReleasePosition);
    session.run_for(Duration::from_millis(200));
    // The fake's own socket kept reading-side audio a Wi-Fi drop never
    // delivers (seconds on macOS loopback); only the sender's side counts.
    let held = device
        .fetches()
        .last()
        .and_then(|fetch| fetch.held_after_cut)
        .expect("the cut ended on a live fetch");
    session.set_lag_rule(LagRule {
        margin: rule.margin + Duration::from_secs_f64(held as f64 / 192_000.0),
        ..rule
    });
    let mut reload = None;
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            if matches!(event, SessionEvent::LagReload { .. }) {
                reload = Some(event);
            }
        }
    }
    session.stop();
    device.join();
    assert!(reload.is_none(), "a second gap after the drop: {reload:?}");
}

// covers: C83
#[test]
fn a_failed_resync_reloads_once_then_ends_with_its_reason() {
    // The Resync's LOAD fails and the recovery's reload plays.
    let device = FakeDevice::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::Error("LOAD_FAILED", json!({}))],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    assert!(session.resync().is_err());
    let seen = run_until(&mut session, Duration::from_secs(15), |event| {
        matches!(
            event,
            SessionEvent::Recovered { .. } | SessionEvent::Ended(_)
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: false })),
        "{seen:?}"
    );
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 3);
    session.stop();
    device.join();

    // The reload fails too: the session ends with a reason, after one try.
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::Error("LOAD_FAILED", json!({"detailedErrorCode": 104})),
        load_script: vec![OnLoad::Play],
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    assert!(session.resync().is_err());
    let seen = run_until(&mut session, Duration::from_secs(15), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    assert!(
        seen.iter().any(|event| matches!(
            event,
            SessionEvent::Ended(SessionEnd::Failed(SessionError::Media(
                MediaError::LoadFailed {
                    detailed_error_code: Some(104)
                }
            )))
        )),
        "{seen:?}"
    );
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 3, "one recovery only");
    device.join();
}

// covers: C86
#[test]
fn a_stop_during_the_reload_after_finished_ends_as_deselected() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::NeverPlay,
        load_script: vec![OnLoad::Play],
        ..Behavior::default()
    });
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let selected = Arc::new(AtomicBool::new(true));
    let mut session = CastSession::start(config(&device), reader, Arc::clone(&selected), |_, _| {})
        .expect("plays");
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "IDLE",
        Some("FINISHED"),
    )));
    let user = thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        selected.store(false, Ordering::SeqCst);
    });
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    user.join().expect("user");
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Ended(SessionEnd::Deselected))),
        "{seen:?}"
    );
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    assert_eq!(count(&device, NS_RECEIVER, "STOP"), 1, "our app is stopped");
    device.join();
}

// covers: C81
#[test]
fn a_resumed_app_without_its_media_reloads_once() {
    // The device's fetch died during the outage: the media GET_STATUS after
    // the reconnect lists nothing, however often it is asked.
    let device = FakeDevice::start(Behavior {
        on_media_status: OnMediaStatus::Empty,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::DropConnection);
    let seen = run_until(&mut session, Duration::from_secs(15), ended_or_recovered);
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: false })),
        "{seen:?}"
    );
    assert!(count(&device, NS_MEDIA, "GET_STATUS") > 1, "asked again");
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 1);
    session.run_for(Duration::from_millis(500));
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2, "one reload only");
    session.stop();
    device.join();
}

const ELSEWHERE: &str = "http://192.0.2.9/elsewhere";

/// Drops the channel of `session` with a level the device never got, its
/// app then holding `media`; after `playback_error` a reload is due too.
fn drop_with_media(
    device: &FakeDevice,
    session: &mut CastSession,
    media: Option<&str>,
    playback_error: bool,
) {
    device.send(Command::Stall);
    session.run_for(Duration::from_millis(100));
    session.set_volume(0.3).expect("sent");
    device.send(Command::AppMedia(media.map(str::to_owned)));
    if playback_error {
        let failed = media_status("transport-1", 0, 1, "IDLE", Some("ERROR"));
        device.send(Command::Send(failed));
    }
    device.send(Command::DropConnection);
}

fn ended_or_recovered(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::Ended(_) | SessionEvent::Recovered { .. }
    )
}

/// The app is another sender's now: nothing but questions reached it.
fn assert_app_left_alone(device: &FakeDevice, seen: &[SessionEvent]) {
    assert!(device.wait_for_hangup(HANG_GUARD));
    assert_eq!(count(device, NS_MEDIA, "LOAD"), 1, "no LOAD: {seen:?}");
    assert_eq!(count(device, NS_MEDIA, "STOP"), 0, "no STOP: {seen:?}");
    assert_eq!(count(device, NS_RECEIVER, "STOP"), 0, "no STOP: {seen:?}");
    assert_eq!(
        count(device, NS_RECEIVER, "SET_VOLUME"),
        0,
        "no level: {seen:?}"
    );
}

// covers: C43, C81
#[test]
fn another_senders_media_on_our_app_after_an_outage_is_a_takeover() {
    for playback_error in [false, true] {
        let device = FakeDevice::start(Behavior::default());
        let (mut session, _feed) = start(&device);
        drop_with_media(&device, &mut session, Some(ELSEWHERE), playback_error);
        let seen = run_until(&mut session, Duration::from_secs(15), ended_or_recovered);
        session.run_for(Duration::from_secs(1));
        session.stop();
        assert!(
            seen.last().is_some_and(ended_in_use),
            "after a playback error {playback_error}: {seen:?}"
        );
        assert_app_left_alone(&device, &seen);
        device.join();
    }
}

// covers: C43, C81
#[test]
fn another_sender_that_loads_moments_after_an_outage_is_not_loaded_over() {
    for playback_error in [false, true] {
        let device = FakeDevice::start(Behavior::default());
        let (mut session, _feed) = start(&device);
        let commands = device.commands();
        let log = Arc::clone(&device.log);
        drop_with_media(&device, &mut session, None, playback_error);
        let sender = thread::spawn(move || {
            wait_for_media_question(&log);
            thread::sleep(Duration::from_secs(1));
            let _ = commands.send(Command::AppMedia(Some(ELSEWHERE.to_owned())));
        });
        let seen = run_until(&mut session, Duration::from_secs(15), ended_or_recovered);
        sender.join().expect("sender");
        session.stop();
        assert!(
            seen.last().is_some_and(ended_in_use),
            "after a playback error {playback_error}: {seen:?}"
        );
        assert_app_left_alone(&device, &seen);
        device.join();
    }
}

fn wait_for_media_question(log: &Mutex<Vec<CastMessage>>) {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        let asked = log.lock().expect("log").iter().any(|message| {
            message.namespace == NS_MEDIA
                && message
                    .payload_utf8
                    .as_deref()
                    .is_some_and(|text| text.contains("\"GET_STATUS\""))
        });
        if asked {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

// covers: C81, C87
#[test]
fn switching_off_before_the_apps_media_is_known_sends_no_stop() {
    for on_media_status in [OnMediaStatus::Empty, OnMediaStatus::Ignore] {
        let device = FakeDevice::start(Behavior {
            on_media_status: on_media_status.clone(),
            ..Behavior::default()
        });
        let (mut session, _feed) = start(&device);
        let selected = session.selected();
        let log = Arc::clone(&device.log);
        let deselect = Arc::clone(&selected);
        let user = thread::spawn(move || {
            wait_for_media_question(&log);
            deselect.store(false, Ordering::SeqCst);
        });
        device.send(Command::DropConnection);
        let until = Instant::now() + Duration::from_secs(10);
        while selected.load(Ordering::SeqCst) && Instant::now() < until {
            session.run_for(Duration::from_millis(20));
        }
        user.join().expect("user");
        session.stop();
        assert!(device.wait_for_hangup(HANG_GUARD));
        assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1, "{on_media_status:?}");
        assert_eq!(count(&device, NS_MEDIA, "STOP"), 0, "{on_media_status:?}");
        assert_eq!(
            count(&device, NS_RECEIVER, "STOP"),
            0,
            "{on_media_status:?}"
        );
        device.join();
    }
}

// covers: C81
#[test]
fn a_resumed_app_that_does_not_say_what_it_plays_is_asked_again_and_gets_no_load() {
    let device = FakeDevice::start(Behavior {
        on_media_status: OnMediaStatus::Ignore,
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    device.send(Command::DropConnection);
    let commands = device.commands();
    let log = Arc::clone(&device.log);
    let answers = thread::spawn(move || {
        thread::sleep(Duration::from_secs(8));
        let received = log.lock().expect("log").clone();
        let _ = commands.send(Command::AppMedia(None));
        let of_load = |message: &&CastMessage| {
            let text = message.payload_utf8.as_deref().unwrap_or_default();
            text.contains("\"LOAD\"")
        };
        received.iter().filter(of_load).count()
    });
    let seen = run_until(&mut session, Duration::from_secs(30), ended_or_recovered);
    assert_eq!(
        answers.join().expect("device"),
        1,
        "no LOAD before an answer"
    );
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. })),
        "{seen:?}"
    );
    assert_eq!(
        count(&device, NS_MEDIA, "LOAD"),
        2,
        "loaded once it answers"
    );
    session.stop();
    device.join();
}

// covers: C55, C81
#[test]
fn a_recovery_on_another_local_address_streams_from_that_address() {
    // The media still plays after the reconnect: only the new address
    // brings the second LOAD.
    let device = FakeDevice::start(Behavior::default());
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let mut config = config(&device);
    config.addresses.push(device.address_v6);
    let selected = Arc::new(AtomicBool::new(true));
    let mut session =
        CastSession::start(config, reader, selected, |_, _| {}).expect("plays on 127.0.0.1");
    assert!(session.stream_url().starts_with("http://127.0.0.1:"));

    device.send(Command::MoveToIpv6);
    let until = Instant::now() + Duration::from_secs(20);
    while count(&device, NS_MEDIA, "LOAD") < 2 && Instant::now() < until {
        session.run_for(Duration::from_millis(50));
    }
    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert_eq!(loads.len(), 2, "loaded again after the reconnect on ::1");
    let url = loads[1]["media"]["contentId"].as_str().expect("a URL");
    assert!(url.starts_with("http://[::1]:"), "{url}");
    assert_eq!(session.stream_url(), url);
    session.stop();
    device.join();
}

// covers: C55, C81
#[test]
fn a_channel_that_drops_again_after_an_address_change_still_brings_the_new_address() {
    let device = FakeDevice::start(Behavior {
        on_media_status: OnMediaStatus::DropOnce,
        ..Behavior::default()
    });
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let mut config = config(&device);
    config.addresses.push(device.address_v6);
    let selected = Arc::new(AtomicBool::new(true));
    let mut session =
        CastSession::start(config, reader, selected, |_, _| {}).expect("plays on 127.0.0.1");

    device.send(Command::MoveToIpv6);
    let seen = run_until(&mut session, Duration::from_secs(20), ended_or_recovered);
    session.run_for(Duration::from_millis(500));
    assert!(!session.is_ended(), "{seen:?}");
    let drops = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::Recovering(_)));
    assert_eq!(drops.count(), 2, "{seen:?}");
    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert_eq!(loads.len(), 2, "{seen:?}");
    let url = loads[1]["media"]["contentId"].as_str().expect("a URL");
    assert!(url.starts_with("http://[::1]:"), "{url}");
    session.stop();
    device.join();
}

// covers: C43, C49
#[test]
fn another_senders_load_during_ours_is_neither_stopped_nor_loaded_over() {
    for (ended_by, lists, plays_first) in [
        ("INTERRUPTED", Some(ELSEWHERE), false),
        ("INTERRUPTED", Some(ELSEWHERE), true),
        ("INTERRUPTED", None, false),
        ("LOAD_CANCELLED", None, false),
        ("LOAD_FAILED", Some(ELSEWHERE), false),
        ("LOAD_FAILED", Some(ELSEWHERE), true),
    ] {
        let case = format!("{ended_by}, lists {lists:?}, plays first {plays_first}");
        let mut load_script = vec![OnLoad::LoadedOver(ended_by, lists)];
        if plays_first {
            load_script.insert(0, OnLoad::Play);
        }
        let loads = load_script.len();
        let device = FakeDevice::start(Behavior {
            load_script,
            ..Behavior::default()
        });
        let (session, _feed) = try_start(&device);
        if plays_first {
            let mut session = session.expect("plays");
            device.send(Command::AppMedia(None));
            device.send(Command::DropConnection);
            let seen = run_until(&mut session, Duration::from_secs(15), ended_or_recovered);
            assert!(seen.last().is_some_and(ended_in_use), "{case}: {seen:?}");
            session.stop();
        } else {
            assert!(session.is_err(), "{case}");
        }
        assert!(device.wait_for_hangup(HANG_GUARD));
        let sent = |namespace, kind| count(&device, namespace, kind);
        assert_eq!(sent(NS_MEDIA, "LOAD"), loads, "{case}");
        assert_eq!(sent(NS_MEDIA, "STOP"), 0, "{case}");
        assert_eq!(sent(NS_RECEIVER, "STOP"), 0, "{case}");
        device.join();
    }
}

// covers: C79, C86
#[test]
fn a_speaker_stays_on_when_the_stream_a_resync_replaced_ends_late() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.resync().expect("plays again");
    let replaced = media_status("transport-1", 0, 1, "IDLE", Some("INTERRUPTED"));
    device.send(Command::Send(replaced));
    session.run_for(Duration::from_millis(500));
    let seen: Vec<SessionEvent> = std::iter::from_fn(|| session.poll_event()).collect();
    assert!(!session.is_ended(), "{seen:?}");
    assert_eq!(session.media_session_id(), Some(2));
    session.stop();
    device.join();
}

/// The header of a PNG of `width` by `height` pixels: all the stream server
/// reads of it.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png
}

fn image_url(load: &Value) -> Option<&str> {
    load["media"]["metadata"]["images"][0]["url"].as_str()
}

fn served(url: &str) -> Vec<u8> {
    let (address, path) = http::split_url(url).expect("url");
    let mut stream =
        http::request(address, &format!("GET {path} HTTP/1.1\r\n\r\n")).expect("connects");
    let (head, body) = http::read_response(&mut stream, Duration::from_millis(200));
    assert_eq!(http::status(&head), 200);
    body
}

// covers: C53, C54
#[test]
fn artwork_given_at_the_start_is_named_by_the_first_load_and_follows_its_track() {
    let device = FakeDevice::start(Behavior::default());
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let selected = Arc::new(AtomicBool::new(true));
    let cover = png(600, 600);
    let config = SessionConfig {
        artwork: Some(cover.clone()),
        ..config(&device)
    };
    let mut session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    let first = device.payloads(NS_MEDIA, "LOAD");
    let url = image_url(&first[0]).expect("the cover's URL");
    assert_eq!(served(url), cover);
    assert_eq!(first[0]["media"]["metadata"]["title"], "First");

    let next = png(300, 300);
    session.set_metadata(Metadata {
        title: Some("Second".to_owned()),
        ..Metadata::default()
    });
    session.set_artwork(next.clone()).expect("served");
    session.resync().expect("plays again");
    let loads = device.payloads(NS_MEDIA, "LOAD");
    let url = image_url(&loads[1]).expect("the new cover's URL");
    assert_eq!(served(url), next);

    session.set_metadata(Metadata {
        title: Some("Third".to_owned()),
        ..Metadata::default()
    });
    session.resync().expect("plays again");
    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert_eq!(loads[2]["media"]["metadata"]["title"], "Third");
    assert_eq!(image_url(&loads[2]), None, "no cover of the track before");
    session.stop();
    device.join();
}

// covers: C71
#[test]
fn device_volume_changes_never_touch_the_samples() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume(0.2).expect("sent");
    let seen = run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, _) if (volume.level - 0.2).abs() < 1e-9),
    );
    assert!(!seen.is_empty());
    // A starved feed thread falls behind real time and the stream fills in silence (C52),
    // so wait for a second of samples that ends in captured audio, not for a fixed time.
    let tail_is_audio = |samples: &[i16]| {
        samples.len() > 48_000 && samples[samples.len() - 100..].iter().all(|s| *s == 9)
    };
    let settled = Instant::now() + Duration::from_millis(500);
    let until = Instant::now() + Duration::from_secs(10);
    let mut samples = fetched_samples(&device);
    while Instant::now() < settled || !tail_is_audio(&samples) {
        assert!(
            Instant::now() < until,
            "no captured audio at the end of the stream in 10 s: {} samples, {} silent, last 8 {:?}",
            samples.len(),
            samples.iter().filter(|s| **s == 0).count(),
            &samples[samples.len().saturating_sub(8)..],
        );
        session.run_for(Duration::from_millis(50));
        samples = fetched_samples(&device);
    }
    assert_eq!(count(&device, NS_RECEIVER, "SET_VOLUME"), 1, "no echo");
    assert!(
        samples.iter().all(|sample| *sample == 9 || *sample == 0),
        "samples as captured, or the silence of a gap"
    );
    session.stop();
    device.join();
}

// covers: C70, C81
#[test]
fn a_level_waiting_for_its_interval_reaches_the_device_after_a_reconnect() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // An interval that outlasts the drop holds the last level waiting on any runner.
    session.set_volume_interval(Duration::from_secs(60));
    session.set_volume(0.4).expect("sent");
    session.set_volume(0.5).expect("waits for the interval");
    device.send(Command::DropConnection);
    assert!(device.wait_for_hangup(HANG_GUARD));
    let last_sent = |device: &FakeDevice| {
        device
            .payloads(NS_RECEIVER, "SET_VOLUME")
            .last()
            .map(|payload| payload["volume"]["level"].clone())
    };
    assert_ne!(last_sent(&device), Some(json!(0.5)), "sent before the drop");
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    let until = Instant::now() + Duration::from_secs(3);
    while last_sent(&device) != Some(json!(0.5)) {
        assert!(
            Instant::now() < until,
            "the level waiting at the drop never reached the device: {:?}",
            device.payloads(NS_RECEIVER, "SET_VOLUME")
        );
        session.run_for(Duration::from_millis(50));
    }
    assert_eq!(device.connection_count(), 2);
    session.stop();
    device.join();
}

// covers: C43, C70
#[test]
fn a_level_waiting_for_its_interval_never_reaches_who_took_the_device_over() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume_interval(Duration::from_secs(2));
    session.set_volume(0.4).expect("sent");
    session.set_volume(0.5).expect("waits for the interval");
    device.send(Command::TakeOver);
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Ended(_))
    });
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME");
    assert!(
        sent.iter()
            .all(|sent| sent["volume"]["level"] != json!(0.5)),
        "{sent:?}"
    );
    device.join();
}

// covers: C68, C70, C81
#[test]
fn a_waiting_level_the_reconnected_device_refuses_is_reported_unanswered() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_volume_interval(Duration::from_secs(60));
    session.set_volume(0.3).expect("sent");
    run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, _) if (volume.level - 0.3).abs() < 1e-9),
    );
    session.set_volume(0.5).expect("waits for the interval");
    device.send(Command::FixVolume);
    device.send(Command::DropConnection);
    assert!(device.wait_for_hangup(HANG_GUARD));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    assert!(
        seen.iter().any(|event| matches!(
            event,
            SessionEvent::VolumeUnanswered { level, .. } if (*level - 0.5).abs() < 1e-9
        )),
        "{seen:?}"
    );
    session.stop();
    device.join();
}

// covers: C68, C70
#[test]
fn a_level_a_fixed_volume_refuses_is_reported_unanswered_under_its_ask() {
    let device = FakeDevice::start(Behavior {
        volume: json!({"level": 0.5, "controlType": "fixed"}),
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    assert_eq!(session.ask_volume(7, 0.5), Err(VolumeError::Fixed));
    let reports: Vec<_> = std::iter::from_fn(|| session.poll_event())
        .filter(|event| matches!(event, SessionEvent::VolumeUnanswered { .. }))
        .collect();
    assert!(
        matches!(
            reports[..],
            [SessionEvent::VolumeUnanswered { ask: 7, level }] if level == 0.5
        ),
        "{reports:?}"
    );
    session.stop();
    device.join();
}

// covers: C37, C81
#[test]
fn a_reconnect_whose_first_status_has_no_level_keeps_the_known_level() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let known = session.volume().expect("volume").level;
    while session.poll_event().is_some() {}
    device.send(Command::ForgetLevel);
    device.send(Command::DropConnection);
    let mut seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    session.run_for(Duration::from_millis(500));
    seen.extend(std::iter::from_fn(|| session.poll_event()));
    assert_eq!(device.connection_count(), 2);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(..))),
        "{seen:?}"
    );
    assert_eq!(session.volume().expect("volume").level, known);
    session.stop();
    device.join();
}

// covers: C70, C81, C104
#[test]
fn a_level_lost_in_an_outage_is_not_sent_over_one_set_on_the_device_meanwhile() {
    // The drag to 0.3 never reached the device; during the outage the user set
    // 0.8 in another controller. The reconnect's status reports 0.8, which the
    // host takes as the user's level (C104); sending 0.3 then drops the speaker
    // to a level its user left.
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.run_for(Duration::from_millis(200));
    while session.poll_event().is_some() {}
    device.send(Command::Stall);
    session.run_for(Duration::from_millis(100));
    session.set_volume(0.3).expect("sent");
    session.run_for(Duration::from_millis(100));
    device.send(Command::SetVolume(0.8, false));
    device.send(Command::DropConnection);
    run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    session.run_for(Duration::from_millis(500));
    while session.poll_event().is_some() {}
    assert_eq!(device.connection_count(), 2);
    let levels: Vec<Value> = device
        .payloads(NS_RECEIVER, "SET_VOLUME")
        .iter()
        .map(|payload| payload["volume"].clone())
        .collect();
    assert!(levels.is_empty(), "sent over the device's 0.8: {levels:?}");
    assert_eq!(session.volume().expect("volume").level, 0.8);
    session.stop();
    device.join();
}

// covers: C70
#[test]
fn a_mute_answered_by_an_unchanged_status_still_reports_the_volume() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.run_for(Duration::from_millis(200));
    while session.poll_event().is_some() {}
    // The device is unmuted already, so it answers with the status it had,
    // as one that ignores a mute does.
    session.set_muted(false).expect("sent");
    run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, true) if !volume.muted),
    );
    session.stop();
    device.join();
}

// covers: C37, C105
#[test]
fn a_fresh_sessions_first_status_without_a_level_sets_no_level() {
    let device = FakeDevice::start(Behavior {
        volume: json!({"muted": false, "controlType": "attenuation"}),
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device);
    session.run_for(Duration::from_millis(500));
    let seen: Vec<_> = std::iter::from_fn(|| session.poll_event()).collect();
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(..))),
        "{seen:?}"
    );
    session.set_volume(0.3).expect("sent");
    run_until(
        &mut session,
        Duration::from_secs(3),
        |event| matches!(event, SessionEvent::Volume(volume, _) if (volume.level - 0.3).abs() < 1e-9),
    );
    session.stop();
    device.join();
}

// covers: C25, C81
#[test]
fn an_oversized_frame_from_the_device_is_a_fault_the_session_recovers_from() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::SendRaw(70_000u32.to_be_bytes().to_vec()));
    let seen = run_until(&mut session, Duration::from_secs(10), |event| {
        matches!(event, SessionEvent::Recovered { .. })
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: false })),
        "{seen:?}"
    );
    assert_eq!(device.connection_count(), 2, "the channel was closed");
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 1);
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1);
    assert!(!session.is_ended());
    session.stop();
    device.join();
}

// covers: C82
#[test]
fn a_close_from_the_running_app_reconnects_its_virtual_connection_and_plays_on() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    device.send(Command::Send(json_message(
        "transport-1",
        "sender-0",
        NS_CONNECTION,
        json!({"type": "CLOSE"}),
    )));
    let app_connects = |device: &FakeDevice| {
        device
            .received()
            .into_iter()
            .filter(|(destination, ns, payload)| {
                destination == "transport-1" && ns == NS_CONNECTION && payload["type"] == "CONNECT"
            })
            .count()
    };
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && app_connects(&device) < 2 {
        session.run_for(Duration::from_millis(50));
    }
    assert_eq!(app_connects(&device), 2, "the app's CONNECT once more");
    session.run_for(Duration::from_millis(500));
    let seen: Vec<SessionEvent> = std::iter::from_fn(|| session.poll_event()).collect();
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Ended(_) | SessionEvent::Recovering(_))),
        "{seen:?}"
    );
    assert_eq!(device.connection_count(), 1, "the same channel");
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 1);
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 1);
    session.stop();
    device.join();
}

// covers: C81, C82
#[test]
fn a_close_from_the_app_on_a_silent_device_recovers_as_a_dead_channel() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // The app closes and the device stops answering status requests, then
    // comes back without the app.
    device.send(Command::SilenceStatus);
    device.send(Command::ClearApps);
    device.send(Command::Send(json_message(
        "transport-1",
        "sender-0",
        NS_CONNECTION,
        json!({"type": "CLOSE"}),
    )));
    let seen = run_until(&mut session, Duration::from_secs(30), |event| {
        matches!(
            event,
            SessionEvent::Recovered { .. } | SessionEvent::Ended(_)
        )
    });
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovering(EndReason::Silent))),
        "{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Recovered { relaunched: true })),
        "{seen:?}"
    );
    assert_eq!(device.connection_count(), 2);
    assert_eq!(count(&device, NS_RECEIVER, "LAUNCH"), 2);
    assert_eq!(count(&device, NS_MEDIA, "LOAD"), 2);
    session.stop();
    device.join();
}

// covers: C131
#[test]
fn a_start_that_fails_after_the_warning_warns_again_next_time() {
    let book = Arc::new(Mutex::new(DeviceKeyBook::new()));
    let authed = |device: &FakeDevice| SessionConfig {
        auth: Some(DeviceAuth::new("dev".to_owned(), false, Arc::clone(&book))),
        ..config(device)
    };
    let refusing = FakeDevice::start(Behavior {
        on_launch: OnLaunch::Refuse("NOT_ALLOWED"),
        ..Behavior::default()
    });
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let selected = Arc::new(AtomicBool::new(true));
    let failed = CastSession::start(authed(&refusing), reader, selected, |_, _| {});
    assert!(failed.is_err());
    assert_eq!(book.lock().expect("book").entry("dev"), None);
    refusing.join();

    let device = FakeDevice::start(Behavior::default());
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer, 9);
    let selected = Arc::new(AtomicBool::new(true));
    let mut session =
        CastSession::start(authed(&device), reader, selected, |_, _| {}).expect("plays");
    assert!(matches!(
        session.poll_event(),
        Some(SessionEvent::DeviceAuth { warn: true, .. })
    ));
    session.stop();
    device.join();
}

/// C143's rule with the default margin and the spacing scaled down 6x.
fn slow_drain_rule() -> LagRule {
    LagRule {
        poll: Duration::from_millis(250),
        settle: Duration::from_secs(2),
        spacing: Duration::from_secs(10),
        max_spacing: Duration::from_secs(40),
        ..LagRule::default()
    }
}

// covers: C143
#[test]
fn a_device_that_reads_slowly_for_a_while_ends_within_the_margin() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let rule = slow_drain_rule();
    session.set_lag_rule(rule);
    let mut seen = Vec::new();
    let watch = |session: &mut CastSession, seen: &mut Vec<SessionEvent>, time: Duration| {
        let until = Instant::now() + time;
        while Instant::now() < until {
            session.run_for(Duration::from_millis(50));
            while let Some(event) = session.poll_event() {
                seen.push(event);
            }
        }
    };
    watch(&mut session, &mut seen, Duration::from_secs(5));
    let usual = diagnostics(&seen)
        .and_then(|d| d.receiver_lag)
        .expect("a lag");
    // The field's 60 s at 75-87% of real time, scaled to 20 s at 80%.
    device.send(Command::PlayAt(0.8));
    watch(&mut session, &mut seen, Duration::from_secs(20));
    device.send(Command::PlayAt(1.0));
    watch(&mut session, &mut seen, Duration::from_secs(25));
    let after = diagnostics(&seen).expect("diagnostics");
    let reloads = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::LagReload { .. }))
        .count();
    let most = seen
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Diagnostics(diagnostics) => diagnostics.receiver_lag,
            _ => None,
        })
        .max();
    session.stop();
    device.join();
    eprintln!(
        "usual {usual:?}, most {most:?}, after {:?} (queued {:?}), {reloads} reloads",
        after.receiver_lag, after.queued,
    );
    // One while it still reads slowly, which does not hold, and one a
    // doubled spacing later, whose fresh fetch clears the queue left standing.
    assert_eq!(reloads, 2);
    assert!(
        after
            .receiver_lag
            .is_some_and(|lag| lag <= usual + rule.margin),
        "the device ends within the margin of its usual lag {usual:?}: {after:?}"
    );
}

// covers: C143
#[test]
fn a_network_drop_shorter_than_the_devices_buffer_brings_no_reload() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        settle: Duration::from_secs(1),
        ..LagRule::default()
    });
    session.run_for(Duration::from_secs(3));
    // The fake plays from a 1 s buffer, so a 0.8 s drop is never heard.
    device.stream_cut.store(true, Ordering::SeqCst);
    session.run_for(Duration::from_millis(800));
    device.stream_cut.store(false, Ordering::SeqCst);
    let mut lag_reloads = 0;
    let until = Instant::now() + Duration::from_secs(6);
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            lag_reloads += usize::from(matches!(event, SessionEvent::LagReload { .. }));
        }
    }
    let loaded = count(&device, NS_MEDIA, "LOAD");
    session.stop();
    device.join();
    assert_eq!(
        (loaded, lag_reloads),
        (1, 0),
        "no reload for a drop never heard"
    );
}

/// C143 with its default polls and margin and a 2 s settle, so the first
/// 5 s poll after the rule is set gives the baseline.
fn default_polls_rule() -> LagRule {
    LagRule {
        settle: Duration::from_secs(2),
        ..LagRule::default()
    }
}

fn run_collecting(session: &mut CastSession, time: Duration) -> Vec<SessionEvent> {
    let until = Instant::now() + time;
    let mut seen = Vec::new();
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            seen.push(event);
        }
    }
    seen
}

/// Seconds between the media `GET_STATUS`es the device got from `since`
/// on, on its own clock.
fn poll_gaps_since(device: &FakeDevice, since: Instant) -> Vec<f64> {
    let polls: Vec<Instant> = device
        .media_poll_times()
        .into_iter()
        .filter(|at| *at >= since)
        .collect();
    polls
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]).as_secs_f64())
        .collect()
}

// The field's slow reader at 80%: its lag grows 0.2 s each second, so it
// crosses the 1.5 s margin 7.5 s after it slows.
// covers: C143
#[test]
fn a_device_that_reads_at_80_percent_is_loaded_again_within_4_s_of_crossing_the_margin() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(default_polls_rule());
    run_collecting(&mut session, Duration::from_secs(6));
    let slowed = Instant::now();
    device.send(Command::PlayAt(0.8));
    run_until(&mut session, Duration::from_secs(25), |event| {
        matches!(event, SessionEvent::LagReload { .. })
    });
    let loads = device.load_times();
    session.stop();
    device.join();
    let crossed = slowed + Duration::from_millis(7500);
    let delay = loads
        .last()
        .expect("a load")
        .saturating_duration_since(crossed);
    eprintln!("reload {delay:?} after the lag crossed the margin");
    assert_eq!(loads.len(), 2, "one reload for lag");
    assert!(
        delay <= Duration::from_millis(4300),
        "the reload comes within 4 s of the crossing, not {delay:?}"
    );
}

// covers: C143
#[test]
fn a_single_status_over_the_margin_brings_no_reload() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(default_polls_rule());
    run_collecting(&mut session, Duration::from_secs(6));
    let marked = Instant::now();
    device.send(Command::Behind(2.0, 1));
    let seen = run_collecting(&mut session, Duration::from_secs(14));
    let polls = poll_gaps_since(&device, marked).len() + 1;
    let loaded = count(&device, NS_MEDIA, "LOAD");
    session.stop();
    device.join();
    let lag_reloads = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::LagReload { .. }))
        .count();
    assert!(polls >= 2, "the status behind was followed by one in step");
    assert_eq!((loaded, lag_reloads), (1, 0), "no reload for one status");
}

// covers: C143
#[test]
fn the_fast_polls_stop_when_the_lag_falls_back_and_while_the_wait_holds() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(default_polls_rule());
    run_collecting(&mut session, Duration::from_secs(6));
    // 1 s over the baseline: past the 0.75 s of the fast poll, under the margin.
    let marked = Instant::now();
    device.send(Command::Behind(1.0, 3));
    run_collecting(&mut session, Duration::from_secs(18));
    let gaps = poll_gaps_since(&device, marked);
    assert!(
        gaps.len() >= 4 && gaps[..3].iter().all(|gap| *gap < 2.6) && gaps[3] > 4.5,
        "polls 2 s apart while behind, 5 s once back in step: {gaps:?}"
    );
    session.resync().expect("resync");
    run_collecting(&mut session, Duration::from_secs(6));
    let resynced = Instant::now();
    device.send(Command::Behind(1.0, 3));
    run_collecting(&mut session, Duration::from_secs(16));
    let gaps = poll_gaps_since(&device, resynced);
    session.stop();
    device.join();
    assert!(
        gaps.len() >= 2 && gaps.iter().all(|gap| *gap > 4.5),
        "the wait after a Resync keeps the 5 s poll: {gaps:?}"
    );
}

/// Runs `session` until the device answered one more media `GET_STATUS`,
/// and a little past it so the session took the answer.
fn run_past_next_poll(session: &mut CastSession, device: &FakeDevice) {
    let polls = device.media_poll_times().len();
    let until = Instant::now() + Duration::from_secs(8);
    while device.media_poll_times().len() == polls && Instant::now() < until {
        session.run_for(Duration::from_millis(20));
    }
    session.run_for(Duration::from_millis(200));
}

// covers: C143
#[test]
fn statuses_that_say_buffering_end_the_fast_poll() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(default_polls_rule());
    run_collecting(&mut session, Duration::from_secs(6));
    device.send(Command::Behind(1.0, 1));
    run_past_next_poll(&mut session, &device);
    device.send(Command::Buffering(true));
    let marked = Instant::now();
    run_collecting(&mut session, Duration::from_secs(15));
    let gaps = poll_gaps_since(&device, marked);
    session.stop();
    device.join();
    assert!(
        gaps.len() >= 2 && gaps.iter().all(|gap| *gap > 4.5),
        "a device that only says BUFFERING is polled every 5 s: {gaps:?}"
    );
}

// covers: C143
#[test]
fn a_buffering_status_between_two_over_the_margin_brings_no_reload() {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    session.set_lag_rule(default_polls_rule());
    run_collecting(&mut session, Duration::from_secs(6));
    device.send(Command::Behind(2.0, 1));
    run_past_next_poll(&mut session, &device);
    // Unrequested statuses less than 2 s after the poll over the margin; the
    // PLAYING one's position is far behind too.
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    session.run_for(Duration::from_millis(100));
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PLAYING",
        None,
    )));
    let seen = run_collecting(&mut session, Duration::from_millis(1200));
    let loaded = count(&device, NS_MEDIA, "LOAD");
    session.stop();
    device.join();
    let lag_reloads = seen
        .iter()
        .filter(|event| matches!(event, SessionEvent::LagReload { .. }))
        .count();
    assert_eq!((loaded, lag_reloads), (1, 0), "no reload within 2 s");
}
