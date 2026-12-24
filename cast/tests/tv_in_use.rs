//! A start nobody asked for, and the same start after a click, on a device
//! as its user left it: watching something, on another input, in standby or
//! idle (C40, C81, C150). Every fake device is watched, so one that can't
//! say so is counted as taken and not passed over.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioReader, audio_ring};
use audiosync_cast::discovery::DeviceId;
use audiosync_cast::error::{EndReason, LaunchError};
use audiosync_cast::group::GroupRecords;
use audiosync_cast::host::{CastHost, CastTarget, DeviceMemory, HostEvent};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::{DEFAULT_MEDIA_RECEIVER, NS_RECEIVER, PLATFORM};
use audiosync_cast::session::{SessionEnd, SessionError, SessionEvent};
use common::{
    Behavior, Command, FakeDevice, OnLaunch, OnMediaStatus, app, json_message, media_status,
    move_records, tv_app,
};
use serde_json::{Value, json};

const TV: DeviceId = DeviceId([0xA1; 16]);
const YOUTUBE: &str = "2C6A6E3D";
const BACKDROP: &str = "E8C28D3C";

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

fn ring() -> (Feed, AudioReader) {
    let (writer, reader) = audio_ring(48_000);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = thread::spawn(move || {
        let start = Instant::now();
        let mut written = 0u32;
        while !flag.load(Ordering::SeqCst) {
            writer.write_i16(&[9i16; 960]);
            written += 1;
            let next = start + Duration::from_millis(10) * written;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    let feed = Feed {
        stop,
        thread: Some(thread),
    };
    (feed, reader)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// It plays, after this many `LAUNCH`es.
    Plays(usize),
    InUse,
    Standby,
    /// It waits for sound, left as it was.
    Quiet,
}

fn waits(end: &SessionEnd) -> Found {
    match end {
        SessionEnd::Failed(SessionError::Launch(LaunchError::InUse(_))) => Found::InUse,
        SessionEnd::Failed(SessionError::Launch(LaunchError::Standby(_))) => Found::Standby,
        SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)) => Found::Quiet,
        other => panic!("the session ended with {other:?}"),
    }
}

fn wait_for(host: &CastHost, mut done: impl FnMut(&HostEvent) -> bool) -> Vec<HostEvent> {
    let until = Instant::now() + Duration::from_secs(30);
    let mut seen = Vec::new();
    while Instant::now() < until {
        while let Some(event) = host.poll_event() {
            let matched = done(&event);
            seen.push(event);
            if matched {
                return seen;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("no matching event in 30 s: {seen:?}");
}

fn begin(device: &FakeDevice, clicked: bool) -> (CastHost, Feed, Vec<HostEvent>) {
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (feed, reader) = ring();
    let target = CastTarget {
        id: TV,
        addresses: vec![device.address],
        group: None,
        records: None,
    };
    host.start_with_artwork(target, 48_000, Metadata::default(), None, reader, clicked)
        .expect("starts");
    let events = wait_for(&host, |event| {
        matches!(event, HostEvent::Started { .. } | HostEvent::Ended { .. })
    });
    (host, feed, events)
}

/// What a start finds, and how often it sent the device a `LAUNCH`, `LOAD`
/// or `STOP` by then.
fn start(behavior: Behavior, clicked: bool) -> (Found, u32) {
    let device = FakeDevice::start(Behavior {
        watched: true,
        ..behavior
    });
    let (mut host, _feed, events) = begin(&device, clicked);
    let found = match events.last() {
        Some(HostEvent::Ended { end, .. }) => waits(end),
        _ => Found::Plays(device.payloads(NS_RECEIVER, "LAUNCH").len()),
    };
    let touched = device.disturbed();
    assert!(host.shutdown());
    if !matches!(found, Found::Plays(_)) {
        assert_eq!(device.disturbed(), touched, "the teardown touched it");
    }
    device.join();
    (found, touched)
}

/// Runs each device through a start nobody asked for and one after a click,
/// which takes every one of them.
fn check(rows: Vec<(&str, Behavior, Found)>) {
    let mut wrong = Vec::new();
    for (tv, behavior, expected) in rows {
        let (found, touched) = start(behavior.clone(), false);
        if found != expected || (touched != 0) != matches!(expected, Found::Plays(_)) {
            wrong.push(format!(
                "{tv}, not clicked: {found:?}, touched {touched} times, expected {expected:?}"
            ));
        }
        let (found, _) = start(behavior, true);
        if !matches!(found, Found::Plays(_)) {
            wrong.push(format!("{tv}, clicked: {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn runs(apps: Vec<Value>) -> Behavior {
    Behavior {
        apps,
        ..Behavior::default()
    }
}

/// Another sender's Default Media Receiver whose media `GET_STATUS` finds
/// `media`.
fn casting(media: Value) -> Behavior {
    Behavior {
        others_media: Some(media),
        ..runs(vec![app(DEFAULT_MEDIA_RECEIVER, "theirs", "their-app")])
    }
}

fn media(state: &str, idle_reason: Option<&str>, content: Option<&str>) -> Value {
    json!([{
        "mediaSessionId": 7,
        "playerState": state,
        "idleReason": idle_reason,
        "currentTime": 12.0,
        "media": content.map(|content| json!({"contentId": content})),
    }])
}

fn flags(active_input: Option<Value>, standby: Option<Value>) -> Behavior {
    Behavior {
        active_input,
        standby,
        ..Behavior::default()
    }
}

// covers: C40, C150
#[test]
fn an_app_opened_with_the_remote_keeps_the_tv() {
    check(vec![
        ("YouTube", runs(vec![tv_app(YOUTUBE)]), Found::InUse),
        (
            "another app",
            runs(vec![tv_app("AndroidNativeApp")]),
            Found::InUse,
        ),
        (
            "an app while the TV says standby",
            Behavior {
                standby: Some(json!(true)),
                active_input: Some(json!(false)),
                ..runs(vec![tv_app(YOUTUBE)])
            },
            Found::InUse,
        ),
        (
            "an app over the idle screen",
            runs(vec![
                app(BACKDROP, "idle", "idle"),
                tv_app("AndroidNativeApp"),
            ]),
            Found::InUse,
        ),
    ]);
}

// covers: C40, C42, C150
#[test]
fn another_senders_default_media_receiver_keeps_the_tv_while_it_plays() {
    const FILM: Option<&str> = Some("http://192.0.2.1/film.mp4");
    check(vec![
        (
            "it plays",
            casting(media("PLAYING", None, FILM)),
            Found::InUse,
        ),
        (
            "it plays while the TV says standby",
            Behavior {
                standby: Some(json!(true)),
                ..casting(media("PLAYING", None, FILM))
            },
            Found::InUse,
        ),
        (
            "it is paused",
            casting(media("PAUSED", None, FILM)),
            Found::InUse,
        ),
        (
            "it loads its next video",
            casting(media("IDLE", None, FILM)),
            Found::InUse,
        ),
        (
            "it plays and names no content",
            casting(media("PLAYING", None, None)),
            Found::InUse,
        ),
        (
            "it doesn't answer what it plays",
            Behavior {
                on_media_status: OnMediaStatus::Ignore,
                ..runs(vec![app(DEFAULT_MEDIA_RECEIVER, "theirs", "their-app")])
            },
            Found::InUse,
        ),
        ("it has no media", casting(json!([])), Found::Plays(0)),
        (
            "it idles without content",
            casting(media("IDLE", None, None)),
            Found::Plays(0),
        ),
        (
            "its video ended",
            casting(media("IDLE", Some("FINISHED"), FILM)),
            Found::Plays(0),
        ),
        (
            "its video ended and the TV shows another input",
            Behavior {
                active_input: Some(json!(false)),
                ..casting(media("IDLE", Some("FINISHED"), FILM))
            },
            Found::InUse,
        ),
        (
            "it has no media and the TV is in standby",
            Behavior {
                standby: Some(json!(true)),
                ..casting(json!([]))
            },
            Found::Standby,
        ),
    ]);
}

// covers: C40, C41, C150
#[test]
fn the_idle_screen_is_nobody_watching() {
    let mut screensaver = tv_app("SomeScreen");
    screensaver["isIdleScreen"] = json!(true);
    check(vec![
        (
            "the backdrop by its id",
            runs(vec![app(BACKDROP, "idle", "idle")]),
            Found::Plays(1),
        ),
        (
            "an app that says it is the idle screen",
            runs(vec![screensaver]),
            Found::Plays(1),
        ),
        (
            "no applications key",
            Behavior {
                no_apps_field: true,
                ..Behavior::default()
            },
            Found::Plays(1),
        ),
    ]);
}

// covers: C37, C40, C150
#[test]
fn a_tv_on_another_input_or_in_standby_is_left_alone() {
    let (yes, no) = (|| Some(json!(true)), || Some(json!(false)));
    check(vec![
        ("another input", flags(no(), no()), Found::InUse),
        (
            "another input, no standby flag",
            flags(no(), None),
            Found::InUse,
        ),
        ("standby", flags(no(), yes()), Found::Standby),
        ("standby on its input", flags(yes(), yes()), Found::Standby),
        ("standby, no input flag", flags(None, yes()), Found::Standby),
    ]);
}

// The last row of each kind is the known limit of C150: somebody watches a
// device that can't say so, and the start takes it.
// covers: C37, C150
#[test]
fn a_flag_that_says_nothing_never_keeps_a_device_silent() {
    let null = || Some(Value::Null);
    let rows = vec![
        ("no flags", flags(None, None), Found::Plays(1)),
        ("null flags", flags(null(), null()), Found::Plays(1)),
        (
            "flags that are no booleans",
            flags(Some(json!("false")), Some(json!(1))),
            Found::Plays(1),
        ),
        (
            "on its input, no standby flag",
            flags(Some(json!(true)), None),
            Found::Plays(1),
        ),
    ];
    check(rows);
}

// covers: C41, C150
#[test]
fn an_app_opened_while_the_start_runs_keeps_the_tv() {
    let opened = Behavior {
        opened_after_status: vec![tv_app(YOUTUBE)],
        ..Behavior::default()
    };
    check(vec![(
        "an app opened after the first status",
        opened,
        Found::InUse,
    )]);

    // The one LAUNCH it got is the one it cancelled.
    let cancelled = Behavior {
        on_launch: OnLaunch::CancelOnce,
        opened_at_launch: vec![tv_app(YOUTUBE)],
        ..Behavior::default()
    };
    assert_eq!(start(cancelled.clone(), false), (Found::InUse, 1));
    assert_eq!(start(cancelled, true).0, Found::Plays(2));
    let free = Behavior {
        on_launch: OnLaunch::CancelOnce,
        ..Behavior::default()
    };
    assert_eq!(start(free, false).0, Found::Plays(2));
}

// covers: C81, C150
#[test]
fn a_comeback_leaves_a_tv_somebody_turned_to_something_else_alone() {
    let rows = [
        (Some(json!(false)), None, Some(Found::InUse)),
        (Some(json!(false)), Some(json!(true)), Some(Found::Standby)),
        (None, None, None),
    ];
    for (active_input, standby, expected) in rows {
        let device = FakeDevice::start(Behavior::default());
        let (mut host, _feed, events) = begin(&device, true);
        assert!(matches!(events.last(), Some(HostEvent::Started { .. })));
        device.send(Command::ClearApps);
        device.send(Command::SetFlags(active_input.clone(), standby.clone()));
        device.send(Command::DropConnection);
        let mut relaunched = false;
        let events = wait_for(&host, |event| match event {
            HostEvent::Session {
                event: SessionEvent::Recovered { relaunched: true },
                ..
            } => {
                relaunched = true;
                true
            }
            HostEvent::Ended { .. } => true,
            _ => false,
        });
        let found = match events.last() {
            Some(HostEvent::Ended { end, .. }) => Some(waits(end)),
            _ => None,
        };
        let device_said = format!("active input {active_input:?}, standby {standby:?}");
        assert_eq!(found, expected, "{device_said}");
        assert_eq!(relaunched, expected.is_none(), "{device_said}");
        let launches = device.payloads(NS_RECEIVER, "LAUNCH").len();
        assert_eq!(launches, 1 + usize::from(relaunched), "{device_said}");
        assert!(host.shutdown());
        device.join();
    }
}

/// How a TV that plays our stream ends it when `takeover` happens: in use, or
/// `None` for a stream somebody stopped with nothing else on the TV.
fn taken_live(takeover: impl FnOnce(&FakeDevice)) -> Option<Found> {
    let device = FakeDevice::start(Behavior {
        watched: true,
        ..Behavior::default()
    });
    let (mut host, _feed, events) = begin(&device, true);
    assert!(matches!(events.last(), Some(HostEvent::Started { .. })));
    let touched = device.disturbed();
    takeover(&device);
    let events = wait_for(&host, |event| matches!(event, HostEvent::Ended { .. }));
    let found = match events.last() {
        Some(HostEvent::Ended {
            end: SessionEnd::TakenOver,
            ..
        }) => None,
        Some(HostEvent::Ended { end, .. }) => Some(waits(end)),
        _ => unreachable!(),
    };
    assert!(host.shutdown());
    assert_eq!(device.disturbed(), touched, "the end touched the TV");
    device.join();
    found
}

fn shows(device: &FakeDevice, apps: Vec<Value>) {
    device.send(Command::SetApps(apps));
    device.send(Command::Broadcast);
}

fn turns(device: &FakeDevice, active_input: Option<Value>, standby: Option<Value>) {
    device.send(Command::ClearApps);
    device.send(Command::SetFlags(active_input, standby));
    device.send(Command::Broadcast);
}

// covers: C43, C141
#[test]
fn a_tv_somebody_puts_something_else_on_while_it_plays_is_in_use() {
    let film = || vec![tv_app(YOUTUBE)];
    let found = [
        ("a film app", taken_live(|tv| shows(tv, film()))),
        (
            "a film app that opens a second after our stream closed",
            taken_live(|tv| {
                tv.send(Command::TakeOver);
                thread::sleep(Duration::from_secs(1));
                shows(tv, film());
            }),
        ),
        (
            "another input",
            taken_live(|tv| turns(tv, Some(json!(false)), None)),
        ),
        (
            "another sender's stream",
            taken_live(|tv| {
                shows(tv, vec![app(DEFAULT_MEDIA_RECEIVER, "theirs", "their-app")]);
            }),
        ),
        (
            "a connection that drops before the film is listed",
            taken_live(|tv| {
                tv.send(Command::TakeOver);
                thread::sleep(Duration::from_millis(500));
                tv.send(Command::DropConnection);
            }),
        ),
        (
            "a film app found after an outage",
            taken_live(|tv| {
                tv.send(Command::SetApps(film()));
                tv.send(Command::DropConnection);
            }),
        ),
    ];
    for (tv, found) in found {
        assert_eq!(found, Some(Found::InUse), "{tv}");
    }
}

// covers: C37, C43
#[test]
fn a_stream_stopped_with_nothing_else_on_the_tv_ends_as_taken_over() {
    let found = [
        ("no app", taken_live(|tv| tv.send(Command::TakeOver))),
        (
            "the idle screen",
            taken_live(|tv| shows(tv, vec![app(BACKDROP, "idle", "idle")])),
        ),
        (
            "flags that say nothing",
            taken_live(|tv| turns(tv, Some(Value::Null), Some(Value::Null))),
        ),
        (
            "standby",
            taken_live(|tv| turns(tv, Some(json!(false)), Some(json!(true)))),
        ),
        (
            "standby, and off the network soon after",
            taken_live(|tv| {
                turns(tv, Some(json!(false)), Some(json!(true)));
                thread::sleep(Duration::from_millis(500));
                tv.send(Command::DropConnection);
            }),
        ),
        (
            "Stop, with our app still open",
            taken_live(|tv| {
                tv.send(Command::Send(media_status(
                    "transport-1",
                    0,
                    1,
                    "IDLE",
                    Some("CANCELLED"),
                )));
            }),
        ),
    ];
    for (tv, found) in found {
        assert_eq!(found, None, "{tv}");
    }
}

/// A TV somebody watches that plays our stream, after a click.
fn playing(behavior: Behavior) -> (FakeDevice, CastHost, Feed) {
    let device = FakeDevice::start(Behavior {
        watched: true,
        ..behavior
    });
    let (host, feed, events) = begin(&device, true);
    assert!(matches!(events.last(), Some(HostEvent::Started { .. })));
    (device, host, feed)
}

// The user turns the TV down, then somebody opens a film at a level of its own.
// covers: C37, C43, C70
#[test]
fn a_level_set_once_our_app_is_gone_is_never_reported_as_the_users() {
    type Takeover = fn(&FakeDevice);
    let takeovers: [(&str, Takeover); 3] = [
        ("a film app", |tv| shows(tv, vec![tv_app(YOUTUBE)])),
        ("our app closed", |tv| tv.send(Command::TakeOver)),
        ("a film app found after an outage", |tv| {
            tv.send(Command::SetApps(vec![tv_app(YOUTUBE)]));
            tv.send(Command::DropConnection);
        }),
    ];
    for (tv, takeover) in takeovers {
        let (device, mut host, _feed) = playing(Behavior::default());
        device.send(Command::SetVolume(0.3, false));
        device.send(Command::Broadcast);
        thread::sleep(Duration::from_millis(300));
        device.send(Command::SetVolume(0.9, true));
        takeover(&device);
        let events = wait_for(&host, |event| matches!(event, HostEvent::Ended { .. }));
        let last = events.iter().rev().find_map(|event| match event {
            HostEvent::Session {
                event: SessionEvent::Volume(volume, _),
                ..
            } => Some((volume.level, volume.muted)),
            _ => None,
        });
        assert_eq!(last, Some((0.3, false)), "{tv}");
        assert!(host.shutdown());
        device.join();
    }
}

// The computer plays from that word on, so our stream must stay off the TV.
// covers: C43
#[test]
fn a_stream_somebody_stopped_says_so_at_once_and_never_plays_again() {
    let media = |state, reason| Command::Send(media_status("transport-1", 0, 1, state, reason));
    for app_open in [false, true] {
        let (device, mut host, _feed) = playing(Behavior::default());
        let touched = device.disturbed();
        let fetches = device.fetches.lock().expect("fetches").len();
        let stopped = Instant::now();
        device.send(if app_open {
            media("IDLE", Some("CANCELLED"))
        } else {
            Command::TakeOver
        });
        wait_for(&host, |event| {
            matches!(
                event,
                HostEvent::Session {
                    event: SessionEvent::Recovering(EndReason::TakenOver),
                    ..
                }
            )
        });
        let told = stopped.elapsed();
        assert!(told < Duration::from_secs(1), "{told:?}");
        device.send(media("PLAYING", None));
        let events = wait_for(&host, |_| true);
        assert!(
            matches!(
                events.as_slice(),
                [HostEvent::Ended {
                    end: SessionEnd::TakenOver,
                    ..
                }]
            ),
            "{events:?}"
        );
        assert!(stopped.elapsed() > told + Duration::from_secs(2));
        assert_eq!(device.disturbed(), touched);
        assert_eq!(device.fetches.lock().expect("fetches").len(), fetches);
        assert!(host.shutdown());
        device.join();
    }
}

// The TV keeps our app listed behind the other input.
// covers: C37, C43
#[test]
fn a_tv_turned_to_another_input_with_our_app_still_listed_is_in_use() {
    let found = taken_live(|tv| {
        tv.send(Command::SetVolume(0.9, false));
        tv.send(Command::SetFlags(Some(json!(false)), None));
        tv.send(Command::Broadcast);
    });
    assert_eq!(found, Some(Found::InUse));
}

// covers: C37, C43
#[test]
fn a_tv_that_reports_another_input_by_mistake_plays_on() {
    let (device, mut host, _feed) = playing(Behavior::default());
    let touched = device.disturbed();
    let asked = || device.payloads(NS_RECEIVER, "GET_STATUS").len();
    let heard = || {
        let fetches = device.fetches.lock().expect("fetches");
        (fetches.len(), fetches.last().map_or(0, |f| f.received))
    };
    for _ in 0..3 {
        let (asks, (streams, bytes)) = (asked(), heard());
        let mistaken = json!({
            "type": "RECEIVER_STATUS",
            "requestId": 0,
            "status": {
                "applications": [app(DEFAULT_MEDIA_RECEIVER, "session-1", "transport-1")],
                "isActiveInput": false,
                "volume": {"level": 0.9, "muted": true},
            },
        });
        let mistaken = json_message(PLATFORM, "*", NS_RECEIVER, mistaken);
        device.send(Command::Send(mistaken));
        thread::sleep(Duration::from_secs(1));
        assert_eq!(asked(), asks + 1);
        let (streams_now, bytes_now) = heard();
        assert_eq!(streams_now, streams);
        // A second of 16-bit stereo at 48 kHz is 192,000 bytes.
        assert!(bytes_now > bytes + 150_000, "{bytes} to {bytes_now}");
    }
    while let Some(event) = host.poll_event() {
        let wrong = match &event {
            HostEvent::Ended { .. } => true,
            HostEvent::Session { event, .. } => match event {
                SessionEvent::Recovering(_) => true,
                SessionEvent::Volume(volume, _) => volume.level == 0.9 || volume.muted,
                _ => false,
            },
            _ => false,
        };
        assert!(!wrong, "{event:?}");
    }
    assert_eq!(device.disturbed(), touched);
    assert!(host.shutdown());
    device.join();
}

// covers: C37, C43
#[test]
fn a_tv_that_never_said_it_shows_our_app_plays_on() {
    let no = || Some(json!(false));
    let rows = [
        ("false from the start", no(), no(), None),
        ("no flag any more", Some(json!(true)), None, None),
        ("null", Some(json!(true)), Some(Value::Null), None),
        ("standby", Some(json!(true)), no(), Some(json!(true))),
    ];
    for (tv, at_start, later, standby) in rows {
        let (device, mut host, _feed) = playing(Behavior {
            active_input: at_start,
            ..Behavior::default()
        });
        device.send(Command::SetFlags(later, standby));
        device.send(Command::Broadcast);
        thread::sleep(Duration::from_secs(1));
        while let Some(event) = host.poll_event() {
            assert!(!matches!(event, HostEvent::Ended { .. }), "{tv}: {event:?}");
        }
        assert!(host.shutdown());
        device.join();
    }
}

// covers: C43
#[test]
fn a_tv_switched_off_while_we_look_who_has_it_ends_at_once() {
    let device = FakeDevice::start(Behavior::default());
    let (mut host, _feed, events) = begin(&device, true);
    assert!(matches!(events.last(), Some(HostEvent::Started { .. })));
    device.send(Command::TakeOver);
    thread::sleep(Duration::from_millis(500));
    let stopped = Instant::now();
    host.stop();
    let events = wait_for(&host, |event| matches!(event, HostEvent::Ended { .. }));
    assert!(
        matches!(
            events.last(),
            Some(HostEvent::Ended {
                end: SessionEnd::Deselected,
                ..
            })
        ),
        "{events:?}"
    );
    assert!(stopped.elapsed() < Duration::from_secs(2));
    assert!(host.shutdown());
    device.join();
}

// The network is away when the user picks the TV and the computer sleeps:
// hours later the start gets through, over a film.
// covers: C151
#[test]
fn a_click_whose_connection_came_much_later_looks_at_the_tv_first() {
    let device = FakeDevice::start(Behavior {
        watched: true,
        ..runs(vec![tv_app(YOUTUBE)])
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    let records = GroupRecords::new(Vec::new());
    let target = CastTarget {
        id: TV,
        addresses: Vec::new(),
        group: None,
        records: Some(records.clone()),
    };
    host.start_with_artwork(target, 48_000, Metadata::default(), None, reader, true)
        .expect("starts");
    thread::sleep(Duration::from_secs(31));
    move_records(&records, device.address);
    let events = wait_for(&host, |event| {
        matches!(event, HostEvent::Started { .. } | HostEvent::Ended { .. })
    });
    match events.last() {
        Some(HostEvent::Ended { end, .. }) => assert_eq!(waits(end), Found::InUse),
        _ => panic!("the film was cut"),
    }
    assert_eq!(device.disturbed(), 0);
    assert!(host.shutdown());
    device.join();
}

/// A start of a device while our own network is down, until a connect failed
/// on that.
fn begin_offline(clicked: bool) -> (CastHost, Feed, GroupRecords) {
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (feed, reader) = ring();
    let records = GroupRecords::new(vec![common::unrouted_address()]);
    let target = CastTarget {
        id: TV,
        addresses: Vec::new(),
        group: None,
        records: Some(records.clone()),
    };
    host.start_with_artwork(target, 48_000, Metadata::default(), None, reader, clicked)
        .expect("starts");
    wait_for(&host, |event| {
        matches!(event, HostEvent::Session {
            event: SessionEvent::ConnectFailed { error, .. }, ..
        } if error.own_network())
    });
    (host, feed, records)
}

/// Our own network is back: what the start finds on `device`.
fn back_online(host: &CastHost, records: &GroupRecords, device: &FakeDevice) -> Found {
    move_records(records, device.address);
    let events = wait_for(host, |event| {
        matches!(event, HostEvent::Started { .. } | HostEvent::Ended { .. })
    });
    match events.last() {
        Some(HostEvent::Ended { end, .. }) => waits(end),
        _ => Found::Plays(device.payloads(NS_RECEIVER, "LAUNCH").len()),
    }
}

// The sound that asked for the start may be over by the time our own network
// is back. Only the user's click still launches then.
// covers: C80, C150, C151
#[test]
fn a_start_over_a_lost_network_waits_for_sound_once_that_is_over() {
    let film = || runs(vec![tv_app(YOUTUBE)]);
    let mut wrong = Vec::new();
    for (clicked, over, tv, expected) in [
        (false, true, Behavior::default(), Found::Quiet),
        (false, true, film(), Found::Quiet),
        (false, false, Behavior::default(), Found::Plays(1)),
        (false, false, film(), Found::InUse),
        (true, true, Behavior::default(), Found::Plays(1)),
        (true, true, film(), Found::Plays(1)),
    ] {
        let row = format!(
            "clicked {clicked}, sound over {over}, {} apps",
            tv.apps.len()
        );
        let device = FakeDevice::start(Behavior {
            watched: true,
            ..tv
        });
        let (mut host, _feed, records) = begin_offline(clicked);
        host.set_quiet(over);
        let found = back_online(&host, &records, &device);
        let left_alone = device.disturbed() == 0;
        if found != expected || left_alone == matches!(expected, Found::Plays(_)) {
            wrong.push(format!("{row}: {found:?}, expected {expected:?}"));
        }
        assert!(host.shutdown());
        device.join();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// covers: C80, C151
#[test]
fn a_click_from_before_a_long_network_loss_waits_for_sound_too() {
    let device = FakeDevice::start(Behavior {
        watched: true,
        ..Behavior::default()
    });
    let (mut host, _feed, records) = begin_offline(true);
    host.set_quiet(true);
    thread::sleep(Duration::from_secs(31));
    assert_eq!(back_online(&host, &records, &device), Found::Quiet);
    assert_eq!(device.disturbed(), 0);
    assert!(host.shutdown());
    device.join();
}

fn told(events: &[HostEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Session {
                event: SessionEvent::DeviceState(said),
                ..
            } => Some(said.clone()),
            _ => None,
        })
        .collect()
}

// covers: C37
#[test]
fn the_log_gets_the_flags_and_the_apps_and_no_names() {
    let device = FakeDevice::start(Behavior {
        active_input: Some(Value::Null),
        standby: Some(json!("off")),
        ..runs(vec![tv_app(YOUTUBE)])
    });
    let (mut host, _feed, events) = begin(&device, true);
    let mut lines = told(&events);
    let status = |active_input: bool| {
        Command::Send(json_message(
            PLATFORM,
            "*",
            NS_RECEIVER,
            json!({"type": "RECEIVER_STATUS", "requestId": 0, "status": {
                "applications": [app(DEFAULT_MEDIA_RECEIVER, "session-1", "transport-1")],
                "isActiveInput": active_input,
            }}),
        ))
    };
    device.send(status(true));
    device.send(status(true));
    device.send(status(false));
    let events = wait_for(
        &host,
        |event| matches!(event, HostEvent::Session { event: SessionEvent::DeviceState(said), .. } if said.contains("input false")),
    );
    lines.extend(told(&events));
    assert_eq!(
        lines,
        [
            "active input null, standby not a flag, app 2C6A6E3D (ANDROID_TV)",
            "active input null, standby not a flag, app CC1AD845",
            "active input true, standby absent, app CC1AD845",
            "active input false, standby absent, app CC1AD845",
        ]
    );
    assert!(host.shutdown());
    device.join();

    let device = FakeDevice::start(runs(vec![tv_app(YOUTUBE)]));
    let (mut host, _feed, events) = begin(&device, false);
    let Some(HostEvent::Ended { end, .. }) = events.last() else {
        panic!("the TV was taken: {events:?}");
    };
    let SessionEnd::Failed(error) = end else {
        panic!("{end:?}");
    };
    assert_eq!(
        error.to_string(),
        "the device is in use (active input true, standby absent, app 2C6A6E3D (ANDROID_TV))"
    );
    assert!(host.shutdown());
    device.join();
}
