//! The host apps' interface (C2, C7, C73, C76, C84) against the fake
//! device: every call returns at once, failures arrive as events, one Cast
//! device at a time, and the format that worked is remembered.

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioReader, AudioWriter, Codec, StreamFormat, audio_ring};
use audiosync_cast::client::{Fingerprint, FingerprintBook, FingerprintChange};
use audiosync_cast::discovery::{DeviceId, DeviceKey, DeviceList};
use audiosync_cast::error::LaunchError;
use audiosync_cast::group::GroupRecords;
use audiosync_cast::host::{
    AttemptId, CastHost, CastTarget, DeviceMemory, HostEvent, MAX_HOST_EVENTS, MAX_MEMORY_DEVICES,
    MAX_OFFSET, MEMORY_VERSION, OUTPUT_SYNC, OutputSync, StartRefused,
};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::{NS_CONNECTION, NS_MEDIA, NS_RECEIVER, PLATFORM};
use audiosync_cast::session::{
    CastSession, Fingerprints, START_UP_BUFFERING, SessionConfig, SessionEnd, SessionError,
    SessionEvent,
};
use common::{
    Behavior, Command, FakeDevice, OnLaunch, OnLoad, OnMediaStatus, json_message, media_status,
};
use serde_json::{Value, json};

const A: DeviceId = DeviceId([0xA1; 16]);
const B: DeviceId = DeviceId([0xB2; 16]);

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

fn ring() -> (Feed, AudioReader) {
    let (writer, reader) = audio_ring(48_000);
    (feed(writer), reader)
}

fn target(id: DeviceId, device: &FakeDevice) -> CastTarget {
    CastTarget {
        id,
        addresses: vec![device.address],
        group: None,
        records: None,
    }
}

/// Polls until `done` matches an event; returns every event seen.
fn wait_for(
    host: &CastHost,
    limit: Duration,
    mut done: impl FnMut(&HostEvent) -> bool,
) -> Vec<HostEvent> {
    let until = Instant::now() + limit;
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
    panic!("no matching event in {limit:?}: {seen:?}");
}

fn started(device: DeviceId) -> impl FnMut(&HostEvent) -> bool {
    move |event| matches!(event, HostEvent::Started { device: d, .. } if *d == device)
}

fn ended(device: DeviceId) -> impl FnMut(&HostEvent) -> bool {
    move |event| matches!(event, HostEvent::Ended { device: d, .. } if *d == device)
}

fn content_types(device: &FakeDevice) -> Vec<String> {
    device
        .payloads(NS_MEDIA, "LOAD")
        .iter()
        .map(|load| {
            load["media"]["contentType"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        })
        .collect()
}

// covers: C2
#[test]
fn a_second_cast_device_is_refused_while_one_runs() {
    let first = FakeDevice::start(Behavior::default());
    let second = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed_a, reader_a) = ring();
    host.start(target(A, &first), 48_000, Metadata::default(), reader_a)
        .expect("starts");
    assert_eq!(host.playing(), Some(A));
    let (_feed_b, reader_b) = ring();
    let refused = host
        .start(target(B, &second), 48_000, Metadata::default(), reader_b)
        .expect_err("one Cast device at a time");
    assert_eq!(refused, StartRefused::Busy { playing: A });
    assert!(refused.to_string().contains("another Cast device"));
    wait_for(&host, Duration::from_secs(10), started(A));

    host.stop();
    assert_eq!(host.playing(), None, "the slot is free at once");
    let (_feed_b, reader_b) = ring();
    host.start(target(B, &second), 48_000, Metadata::default(), reader_b)
        .expect("starts after the stop");
    let mut order = Vec::new();
    wait_for(&host, Duration::from_secs(15), |event| {
        match event {
            HostEvent::Ended { device, .. } => order.push(("ended", *device)),
            HostEvent::Started { device, .. } => order.push(("started", *device)),
            _ => {}
        }
        matches!(event, HostEvent::Started { device, .. } if *device == B)
    });
    assert_eq!(
        order,
        [("ended", A), ("started", B)],
        "the first is torn down before the second starts"
    );
    assert_eq!(first.payloads(NS_MEDIA, "STOP").len(), 1);
    assert!(host.shutdown());
    first.join();
    second.join();
}

// covers: C7
#[test]
fn a_failing_cast_session_never_blocks_the_host_or_its_audio() {
    // The device never answers LAUNCH: the worker waits seconds for it.
    let silent = FakeDevice::start(Behavior {
        on_launch: OnLaunch::Ignore,
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (writer, reader) = audio_ring(4_800);
    let calls = Instant::now();
    host.start(target(A, &silent), 48_000, Metadata::default(), reader)
        .expect("starts");
    host.set_volume(0.5);
    host.set_muted(true);
    host.step_volume(true);
    host.resync();
    let _ = host.poll_event();
    assert!(
        calls.elapsed() < Duration::from_secs(2),
        "the host's calls waited on the device: {:?}",
        calls.elapsed()
    );
    assert!(silent.wait_for("LAUNCH", Duration::from_secs(10)));
    // The capture's writes go on and never wait, with or without a reader.
    for _ in 0..20 {
        writer.write_i16(&[1; 960]);
    }
    // The launch wait gives up at the stop, long before its own timeout.
    host.stop();
    let events = wait_for(&host, Duration::from_secs(3), ended(A));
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
    silent.join();

    // A refused launch is an event, and the host goes on to the next device.
    let refusing = FakeDevice::start(Behavior {
        on_launch: OnLaunch::Refuse("NOT_ALLOWED"),
        ..Behavior::default()
    });
    let (_feed, reader) = ring();
    host.start(target(A, &refusing), 48_000, Metadata::default(), reader)
        .expect("starts");
    let events = wait_for(&host, Duration::from_secs(20), ended(A));
    assert!(
        matches!(
            events.last(),
            Some(HostEvent::Ended {
                end: SessionEnd::Failed(SessionError::Launch(_)),
                ..
            })
        ),
        "{events:?}"
    );
    writer.write_i16(&[1; 960]);
    refusing.join();

    let working = FakeDevice::start(Behavior::default());
    let (_feed, reader) = ring();
    host.start(target(B, &working), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(B));
    assert!(host.shutdown());
    working.join();
}

// The host's commands run in order, so a level waits for the launch.
// covers: C65
#[test]
fn a_level_set_while_starting_reaches_the_device_after_the_launch() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    host.set_volume(0.3);
    assert!(device.wait_for("SET_VOLUME", Duration::from_secs(10)));
    let types = device.types();
    let launch = types
        .iter()
        .position(|kind| kind == "LAUNCH")
        .expect("LAUNCH");
    let level = types.iter().position(|kind| kind == "SET_VOLUME");
    assert!(level > Some(launch), "{types:?}");
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME");
    assert_eq!(sent[0]["volume"]["level"], 0.3);
    assert!(host.shutdown());
    device.join();
}

// covers: C73, C76
#[test]
fn a_whole_session_sends_no_clock_and_nothing_for_group_delay() {
    assert_eq!(OUTPUT_SYNC, OutputSync::MeasuredOffset);
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    host.set_volume(0.3);
    host.set_muted(false);
    host.step_volume(false);
    host.set_metadata(Metadata {
        title: Some("Next".to_owned()),
        ..Metadata::default()
    });
    host.resync();
    assert!(device.wait_for_count("LOAD", 2, Duration::from_secs(10)));
    host.stop();
    wait_for(&host, Duration::from_secs(15), ended(A));

    let known: BTreeSet<&str> = [
        "CONNECT",
        "CLOSE",
        "PING",
        "PONG",
        "GET_STATUS",
        "LAUNCH",
        "LOAD",
        "SET_VOLUME",
        "STOP",
    ]
    .into_iter()
    .collect();
    let sent: BTreeSet<String> = device.types().into_iter().collect();
    for kind in &sent {
        assert!(known.contains(kind.as_str()), "unexpected message {kind}");
    }
    fn has_time_key(value: &Value) -> bool {
        match value {
            Value::Object(map) => map.iter().any(|(key, value)| {
                let key = key.to_ascii_lowercase();
                key.contains("time")
                    || key.contains("delay")
                    || key.contains("clock")
                    || has_time_key(value)
            }),
            Value::Array(items) => items.iter().any(has_time_key),
            _ => false,
        }
    }
    for (_, namespace, payload) in device.received() {
        assert!(!has_time_key(&payload), "{namespace}: {payload}");
    }
    assert!(host.shutdown());
    device.join();
}

// covers: C77
#[test]
fn queue_state_and_current_time_never_change_the_offset_or_reload() {
    let mut memory = DeviceMemory::default();
    memory.set_offset(A, Duration::from_millis(1_850));
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(memory).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    let before = host.memory();
    assert_eq!(before.offset(&A), Some(Duration::from_millis(1_850)));

    let queue = json!({
        "items": [
            {"itemId": 1, "media": {"contentId": "elsewhere-1"}},
            {"itemId": 2, "media": {"contentId": "elsewhere-2"}},
        ],
        "loadingItemId": 2,
        "preloadedItemId": 2,
        "repeatMode": "REPEAT_ALL",
        "queueData": {"startIndex": 1, "shuffle": true},
    });
    // The BUFFERING below must count as a dry run, which a start-up one does not.
    thread::sleep(START_UP_BUFFERING);
    for (state, current_time) in [
        ("BUFFERING", 0.0),
        ("PLAYING", 400.0),
        ("BUFFERING", 401.0),
        ("PLAYING", 0.2),
    ] {
        let mut entry = queue.clone();
        entry["mediaSessionId"] = json!(1);
        entry["playerState"] = json!(state);
        entry["currentTime"] = json!(current_time);
        device.send(Command::Send(json_message(
            "transport-1",
            "*",
            NS_MEDIA,
            json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [entry]}),
        )));
        thread::sleep(Duration::from_millis(200));
    }
    let mut seen = wait_for(&host, Duration::from_secs(5), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Rebuffering,
                ..
            }
        )
    });
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        seen.extend(std::iter::from_fn(|| host.poll_event()));
        thread::sleep(Duration::from_millis(20));
    }

    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, HostEvent::MemoryChanged | HostEvent::Ended { .. })),
        "{seen:?}"
    );
    assert_eq!(host.memory(), before, "the offset is the user's alone");
    assert_eq!(device.payloads(NS_MEDIA, "LOAD").len(), 1, "no reload");
    let answered: BTreeSet<&str> = ["CONNECT", "PING", "PONG", "GET_STATUS", "LAUNCH", "LOAD"]
        .into_iter()
        .collect();
    for kind in device.types() {
        assert!(
            answered.contains(kind.as_str()),
            "unexpected message {kind}"
        );
    }
    assert!(host.shutdown());
    device.join();
}

fn png(side: u32) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&side.to_be_bytes());
    png.extend_from_slice(&side.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png
}

fn has_image(load: &Value) -> bool {
    load["media"]["metadata"]["images"][0]["url"].is_string()
}

// covers: C53
#[test]
fn artwork_reaches_the_first_load_and_every_load_after_set_artwork() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    let metadata = Metadata {
        title: Some("First".to_owned()),
        ..Metadata::default()
    };
    let artwork = Some(png(600));
    host.start_with_artwork(target(A, &device), 48_000, metadata, artwork, reader, true)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));

    host.set_metadata(Metadata {
        title: Some("Second".to_owned()),
        ..Metadata::default()
    });
    host.resync();
    assert!(device.wait_for_count("LOAD", 2, Duration::from_secs(10)));
    host.set_metadata(Metadata::default());
    host.set_artwork(png(300));
    host.resync();
    assert!(device.wait_for_count("LOAD", 3, Duration::from_secs(10)));
    host.stop();
    wait_for(&host, Duration::from_secs(15), ended(A));

    let loads = device.payloads(NS_MEDIA, "LOAD");
    assert!(has_image(&loads[0]), "{}", loads[0]);
    assert!(!has_image(&loads[1]), "new metadata drops the cover before");
    assert_eq!(loads[1]["media"]["metadata"]["title"], "Second");
    assert!(has_image(&loads[2]), "{}", loads[2]);
    assert_eq!(
        loads[2]["media"]["metadata"],
        json!({
            "metadataType": 3,
            "images": [{"url": loads[2]["media"]["metadata"]["images"][0]["url"]}],
        })
    );
    assert!(host.shutdown());
    device.join();
}

// covers: C18
#[test]
fn the_address_a_session_reached_is_stored_under_the_id_a_browse_found() {
    let device = FakeDevice::start(Behavior::default());
    let typed = device.address;
    let mut list = DeviceList::new();
    list.found_as(typed, A);
    list.add_manual(typed);
    let records = GroupRecords::new(vec![typed]);
    list.follow(DeviceKey::Manual(typed), &records);
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    let found = CastTarget {
        records: Some(records),
        ..target(B, &device)
    };
    host.start(found, 48_000, Metadata::default(), reader)
        .expect("starts");
    let events = wait_for(&host, Duration::from_secs(10), started(B));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, HostEvent::MemoryChanged)),
        "the app is told to store it"
    );
    let stored: Value = serde_json::from_str(&host.memory().to_json()).expect("JSON");
    assert_eq!(stored[A.to_string()]["address"], json!(typed.to_string()));
    host.stop();
    wait_for(&host, Duration::from_secs(15), ended(B));
    device.join();
}

// covers: C84
#[test]
fn the_format_that_worked_is_tried_first_next_time() {
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let refuses_wav = FakeDevice::start(Behavior {
        on_load_of: Some(("audio/wav", OnLoad::Error("LOAD_FAILED", json!({})))),
        ..Behavior::default()
    });
    let (_feed, reader) = ring();
    host.start(target(A, &refuses_wav), 48_000, Metadata::default(), reader)
        .expect("starts");
    let events = wait_for(&host, Duration::from_secs(15), started(A));
    assert!(matches!(
        events.last(),
        Some(HostEvent::Started { format, .. }) if format.codec() == Codec::Flac
    ));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, HostEvent::MemoryChanged))
    );
    assert_eq!(host.memory().format(&A), Codec::Flac);
    assert_eq!(host.memory().format(&B), Codec::Wav);
    host.stop();
    wait_for(&host, Duration::from_secs(15), ended(A));
    refuses_wav.join();

    // The stored memory survives a restart of the host.
    let stored = host.memory().to_json();
    assert!(host.shutdown());
    let mut host = CastHost::new(DeviceMemory::from_json(&stored)).expect("worker");
    let plays_both = FakeDevice::start(Behavior::default());
    let (_feed, reader) = ring();
    host.start(target(A, &plays_both), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    assert_eq!(content_types(&plays_both), ["audio/flac"]);
    host.stop();
    wait_for(&host, Duration::from_secs(15), ended(A));
    plays_both.join();

    // FLAC refused now: the attempt ends, and the next one starts with WAV.
    let refuses_flac = FakeDevice::start(Behavior {
        on_load_of: Some(("audio/flac", OnLoad::Error("LOAD_FAILED", json!({})))),
        on_media_status: OnMediaStatus::IdleUntilLoaded,
        ..Behavior::default()
    });
    let (_feed, reader) = ring();
    host.start(
        target(A, &refuses_flac),
        48_000,
        Metadata::default(),
        reader,
    )
    .expect("starts");
    let events = wait_for(&host, Duration::from_secs(15), ended(A));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, HostEvent::MemoryChanged))
    );
    assert_eq!(host.memory().format(&A), Codec::Wav);
    let (_feed, reader) = ring();
    host.start(
        target(A, &refuses_flac),
        48_000,
        Metadata::default(),
        reader,
    )
    .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    assert_eq!(content_types(&refuses_flac), ["audio/flac", "audio/wav"]);
    assert!(host.shutdown());
    refuses_flac.join();
}

#[test]
fn device_memory_keeps_formats_offsets_and_addresses_and_skips_damaged_entries() {
    let mut memory = DeviceMemory::default();
    memory.set_offset(A, Duration::from_millis(1_850));
    let restored = DeviceMemory::from_json(&memory.to_json());
    assert_eq!(restored, memory);
    assert_eq!(restored.offset(&A), Some(Duration::from_millis(1_850)));
    assert_eq!(restored.offset(&B), None);

    let text = format!(
        r#"{{"{A}": {{"format": "flac", "offsetMs": 900, "address": "192.0.2.41:8009"}}, "not-an-id": {{"format": "flac"}}, "{B}": {{"format": "mp3", "offsetMs": -4, "address": "speaker.local"}}}}"#
    );
    let memory = DeviceMemory::from_json(&text);
    assert_eq!(memory.format(&A), Codec::Flac);
    assert_eq!(memory.offset(&A), Some(Duration::from_millis(900)));
    assert_eq!(memory.format(&B), Codec::Wav);
    assert_eq!(memory.offset(&B), None);
    let reached = SocketAddr::from(([192, 0, 2, 41], 8009));
    assert_eq!(memory.address(&A), Some(reached));
    assert_eq!(memory.address(&B), None);
    assert_eq!(DeviceMemory::from_json(&memory.to_json()), memory);
    let mut filled = DeviceMemory::default();
    filled.fill_from(&memory);
    assert_eq!(filled, memory);
    assert_eq!(DeviceMemory::from_json("not json"), DeviceMemory::default());
    assert_eq!(DeviceMemory::read_json("not json"), None);
    assert_eq!(DeviceMemory::read_json("[]"), None);
    assert_eq!(DeviceMemory::read_json("{}"), Some(DeviceMemory::default()));
    assert_eq!(
        DeviceMemory::read_json(r#"{"not-an-id": {"offsetMs": 900}}"#),
        Some(DeviceMemory::default()),
        "every entry damaged"
    );
    assert_eq!(DeviceMemory::read_json(&text), Some(memory.clone()));
    let damaged = DeviceMemory::from_json(&format!(r#"{{"{A}": {{"offsetMs": 60000}}}}"#));
    assert_eq!(damaged.offset(&A), Some(MAX_OFFSET), "clamped on load");
    assert_eq!(MAX_OFFSET, Duration::from_secs(20));
    let mut long = DeviceMemory::default();
    long.set_offset(A, Duration::from_secs(30));
    assert_eq!(
        DeviceMemory::from_json(&long.to_json()).offset(&A),
        long.offset(&A),
        "an offset reads back after a restart as it was set"
    );

    let mut host = CastHost::new(memory).expect("worker");
    host.set_offset(B, Duration::from_millis(40));
    assert_eq!(host.memory().offset(&B), Some(Duration::from_millis(40)));
    assert!(host.shutdown());
}

#[test]
fn device_memory_keeps_its_first_devices_up_to_the_cap() {
    let ids: Vec<DeviceId> = (0..MAX_MEMORY_DEVICES as u16 + 50)
        .map(|n| {
            let mut id = [0; 16];
            id[..2].copy_from_slice(&n.to_be_bytes());
            DeviceId(id)
        })
        .collect();
    let entries: Vec<String> = ids
        .iter()
        .map(|id| format!(r#""{id}": {{"offsetMs": 10}}"#))
        .collect();
    let memory = DeviceMemory::read_json(&format!("{{{}}}", entries.join(","))).expect("reads");
    let kept: Vec<&DeviceId> = ids
        .iter()
        .filter(|id| memory.offset(id).is_some())
        .collect();
    assert_eq!(kept, ids[..MAX_MEMORY_DEVICES].iter().collect::<Vec<_>>());
}

#[test]
fn device_memory_writes_its_version_and_turns_down_a_newer_one() {
    let mut memory = DeviceMemory::default();
    memory.set_offset(A, Duration::from_millis(900));
    let written: Value = serde_json::from_str(&memory.to_json()).expect("json");
    assert_eq!(written["version"], json!(MEMORY_VERSION));
    let entry = format!(r#""{A}": {{"offsetMs": 900}}"#);
    assert_eq!(
        DeviceMemory::read_json(&format!("{{{entry}}}")),
        Some(memory.clone()),
        "a file without a version is the current format"
    );
    assert_eq!(
        DeviceMemory::read_json(&format!(r#"{{"version": {MEMORY_VERSION}, {entry}}}"#)),
        Some(memory)
    );
    assert_eq!(
        DeviceMemory::read_json(&format!(
            r#"{{"version": {}, {entry}}}"#,
            MEMORY_VERSION + 1
        )),
        None
    );
}

#[test]
fn a_rate_the_spec_does_not_allow_is_refused_at_once() {
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_writer, reader) = audio_ring(4_800);
    let target = CastTarget {
        id: A,
        addresses: Vec::new(),
        group: None,
        records: None,
    };
    assert_eq!(
        host.start(target, 32_000, Metadata::default(), reader),
        Err(StartRefused::Rate(32_000))
    );
    assert_eq!(host.playing(), None);
    assert!(host.shutdown());
}

#[test]
fn the_worker_runs_until_shutdown() {
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    assert!(host.is_running());
    assert!(host.shutdown());
    assert!(!host.is_running());
}

/// Every attempt's `Ended`, by attempt, from the events seen.
fn ends(events: &[HostEvent]) -> Vec<AttemptId> {
    events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Ended { attempt, .. } => Some(*attempt),
            _ => None,
        })
        .collect()
}

// covers: C43
#[test]
fn a_start_that_another_senders_load_ends_leaves_the_device_in_use() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::LoadedOver("INTERRUPTED", Some("http://192.0.2.9/elsewhere")),
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    let events = wait_for(&host, Duration::from_secs(15), ended(A));
    let Some(HostEvent::Ended { end, .. }) = events.last() else {
        panic!("{events:?}");
    };
    assert!(
        matches!(
            end,
            SessionEnd::Failed(SessionError::Launch(LaunchError::InUse(_)))
        ),
        "{end:?}"
    );
    assert!(host.shutdown());
    device.join();
}

#[test]
fn every_attempt_ends_exactly_once_even_when_stopped_or_shut_down_while_starting() {
    let silent = FakeDevice::start(Behavior {
        on_launch: OnLaunch::Ignore,
        ..Behavior::default()
    });
    let working = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let mut events = Vec::new();

    // Stopped during the launch, then the same device again at once.
    let (_feed, reader) = ring();
    let first = host
        .start(target(A, &silent), 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(silent.wait_for("LAUNCH", Duration::from_secs(10)));
    host.stop();
    let (_feed, reader) = ring();
    let second = host
        .start(target(A, &working), 48_000, Metadata::default(), reader)
        .expect("the slot is free after the stop");
    assert_ne!(first, second);
    events.extend(wait_for(&host, Duration::from_secs(10), started(A)));
    assert!(matches!(
        events.last(),
        Some(HostEvent::Started { attempt, .. }) if *attempt == second
    ));
    assert_eq!(ends(&events), [first], "the old attempt's end is its own");
    host.stop();
    events.extend(wait_for(&host, Duration::from_secs(10), ended(A)));

    // Shut down during the launch: the teardown keeps to C88's 3 s.
    let (_feed, reader) = ring();
    let third = host
        .start(target(B, &silent), 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(silent.wait_for_count("LAUNCH", 2, Duration::from_secs(10)));
    let quitting = Instant::now();
    assert!(host.shutdown(), "the worker finished in time");
    assert!(quitting.elapsed() < Duration::from_millis(3_500));
    events.extend(std::iter::from_fn(|| host.poll_event()));
    assert_eq!(ends(&events), [first, second, third]);
    for event in &events {
        if let HostEvent::Session { attempt, .. } | HostEvent::Started { attempt, .. } = event {
            assert!([first, second, third].contains(attempt));
        }
    }
    let (_writer, reader) = audio_ring(4_800);
    assert_eq!(
        host.start(target(A, &working), 48_000, Metadata::default(), reader),
        Err(StartRefused::Closed)
    );
    silent.join();
    working.join();
}

// Partly C80 and C81: recovery and its connect retries reach the host while
// the device is still unreachable, not when the retries end.
#[test]
fn recovery_and_its_retries_reach_the_host_while_the_device_is_unreachable() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    // Powered off: the channel drops and nothing listens any more.
    device.join();
    let mut events = wait_for(&host, Duration::from_secs(10), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Recovering(_),
                ..
            }
        )
    });
    events.extend(wait_for(&host, Duration::from_secs(10), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::ConnectFailed { .. },
                ..
            }
        )
    }));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, HostEvent::Ended { .. })),
        "{events:?}"
    );
    host.stop();
    let events = wait_for(&host, Duration::from_secs(3), ended(A));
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
    assert!(host.shutdown());
}

// Partly C80 and C81: events held for a host that stopped polling go out
// ahead of a later recovery's, which still arrive while the device is
// unreachable instead of after the retries end.
#[test]
fn held_events_do_not_hold_back_a_later_recovery() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    // Each fails at once and fills the outbox while the host doesn't poll.
    for _ in 0..MAX_HOST_EVENTS + 16 {
        host.set_volume(f64::NAN);
    }
    thread::sleep(Duration::from_millis(500));
    // A reconnect that works: its events find the outbox full and are held.
    device.send(Command::DropConnection);
    assert!(device.wait_for_count("GET_STATUS", 3, Duration::from_secs(10)));
    thread::sleep(Duration::from_millis(500));
    // Powered off: the next recovery retries until the device is deselected.
    device.join();
    let mut recovering = 0;
    let events = wait_for(&host, Duration::from_secs(10), |event| match event {
        HostEvent::Session {
            event: SessionEvent::Recovering(_),
            ..
        } => {
            recovering += 1;
            false
        }
        HostEvent::Session {
            event: SessionEvent::ConnectFailed { .. },
            ..
        } => recovering == 2,
        _ => false,
    });
    let order: Vec<&SessionEvent> = events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Session { event, .. }
                if matches!(
                    event,
                    SessionEvent::Recovering(_)
                        | SessionEvent::Recovered { .. }
                        | SessionEvent::ConnectFailed { .. }
                ) =>
            {
                Some(event)
            }
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            order.as_slice(),
            [
                SessionEvent::Recovering(_),
                SessionEvent::Recovered { relaunched: false },
                SessionEvent::Recovering(_),
                SessionEvent::ConnectFailed { .. },
            ]
        ),
        "{order:?}"
    );
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C70
#[test]
fn a_volume_change_while_the_host_falls_behind_still_reaches_it() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    // Each fails at once and fills the outbox while the host doesn't poll.
    for _ in 0..MAX_HOST_EVENTS + 16 {
        host.set_volume(f64::NAN);
    }
    thread::sleep(Duration::from_millis(500));
    for level in [0.6, 0.7] {
        device.send(Command::Send(json_message(
            PLATFORM,
            "*",
            NS_RECEIVER,
            json!({"type": "RECEIVER_STATUS", "requestId": 0, "status": {
                "volume": {"level": level, "muted": false, "controlType": "attenuation", "stepInterval": 0.05},
            }}),
        )));
        thread::sleep(Duration::from_millis(500));
    }
    let events = wait_for(&host, Duration::from_secs(5), |event| {
        matches!(
            event,
            HostEvent::Session { event: SessionEvent::Volume(volume, _), .. }
                if (volume.level - 0.7).abs() < 1e-9
        )
    });
    let levels: Vec<f64> = events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Session {
                event: SessionEvent::Volume(volume, _),
                ..
            } => Some(volume.level),
            _ => None,
        })
        .collect();
    assert_eq!(levels, [0.7], "the newer level replaces the waiting one");
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C81
#[test]
fn reconnects_are_spaced_and_an_announcement_cuts_the_wait_short() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    let recovered = |event: &HostEvent| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Recovered { .. },
                ..
            }
        )
    };
    device.send(Command::DropConnection);
    wait_for(&host, Duration::from_secs(10), recovered);
    assert_eq!(device.connection_count(), 2, "the first one at once");

    let dropped = Instant::now();
    device.send(Command::DropConnection);
    wait_for(&host, Duration::from_secs(10), recovered);
    assert!(
        dropped.elapsed() >= Duration::from_secs(1),
        "the next one waits 1 s: {:?}",
        dropped.elapsed()
    );

    // The one after waits 2 s, unless the device announces itself.
    let dropped = Instant::now();
    device.send(Command::DropConnection);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(device.connection_count(), 3, "still waiting");
    host.announced(A);
    while device.connection_count() < 4 && dropped.elapsed() < Duration::from_millis(1_500) {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(device.connection_count(), 4, "{:?}", dropped.elapsed());
    wait_for(&host, Duration::from_secs(10), recovered);
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C81, C105
#[test]
fn a_level_set_while_the_device_is_away_is_the_only_one_its_relaunch_gets() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    let recovered = |event: &HostEvent| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Recovered { .. },
                ..
            }
        )
    };
    // The reconnect after a recent one waits 1 s, in which the user moves the level.
    device.send(Command::DropConnection);
    wait_for(&host, Duration::from_secs(10), recovered);
    device.send(Command::SetVolume(0.9, false));
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    wait_for(&host, Duration::from_secs(10), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Recovering(_),
                ..
            }
        )
    });
    host.set_volume(0.3);
    host.set_volume(0.2);
    wait_for(&host, Duration::from_secs(10), recovered);
    thread::sleep(Duration::from_millis(500));
    let levels: Vec<Value> = device
        .payloads(NS_RECEIVER, "SET_VOLUME")
        .iter()
        .map(|payload| payload["volume"]["level"].clone())
        .collect();
    assert!(
        !levels.is_empty() && levels.iter().all(|level| *level == json!(0.2)),
        "{levels:?}"
    );
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

/// A session a moment after its recovery, whose relaunch waited for its app
/// while `user` moved the volume.
fn during_a_relaunch(user: impl FnOnce(&CastHost)) -> (FakeDevice, CastHost, Feed) {
    let device = FakeDevice::start(Behavior {
        on_launch: OnLaunch::StartAfter(Duration::from_millis(700)),
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    device.send(Command::ClearApps);
    device.send(Command::DropConnection);
    assert!(device.wait_for_count("LAUNCH", 2, Duration::from_secs(10)));
    user(&host);
    wait_for(&host, Duration::from_secs(10), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::Recovered { .. },
                ..
            }
        )
    });
    thread::sleep(Duration::from_millis(500));
    (device, host, feed)
}

// covers: C69, C81
#[test]
fn a_level_set_during_a_relaunch_replaces_the_steps_before_it_only() {
    let (device, mut host, _feed) = during_a_relaunch(|host| {
        for _ in 0..3 {
            host.step_volume(true);
        }
        host.set_muted(true);
        host.set_volume(0.1);
        host.step_volume(true);
    });
    let sent = device.payloads(NS_RECEIVER, "SET_VOLUME");
    let levels: Vec<f64> = sent
        .iter()
        .filter_map(|payload| payload["volume"]["level"].as_f64())
        .collect();
    assert_eq!(levels.len(), 2, "{sent:?}");
    assert!((levels[0] - 0.1).abs() < 1e-9, "{sent:?}");
    assert!((levels[1] - 0.15).abs() < 1e-9, "{sent:?}");
    let mutes = sent
        .iter()
        .filter(|payload| payload["volume"]["muted"] == json!(true));
    assert_eq!(mutes.count(), 1, "{sent:?}");
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C81, C105
#[test]
fn a_level_set_during_a_relaunch_goes_out_once_and_before_its_load() {
    let (device, mut host, _feed) = during_a_relaunch(|host| {
        host.set_volume(0.2);
    });
    let types = device.types();
    let sent: Vec<&str> = types
        .iter()
        .map(String::as_str)
        .filter(|kind| ["LAUNCH", "LOAD", "SET_VOLUME"].contains(kind))
        .collect();
    assert_eq!(sent, ["LAUNCH", "LOAD", "LAUNCH", "SET_VOLUME", "LOAD"]);
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C70, C81
#[test]
fn a_mute_set_during_a_relaunch_goes_out_once_and_before_its_load() {
    let (device, mut host, _feed) = during_a_relaunch(|host| host.set_muted(true));
    let types = device.types();
    let sent: Vec<&str> = types
        .iter()
        .map(String::as_str)
        .filter(|kind| ["LAUNCH", "LOAD", "SET_VOLUME"].contains(kind))
        .collect();
    assert_eq!(sent, ["LAUNCH", "LOAD", "LAUNCH", "SET_VOLUME", "LOAD"]);
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(A));
    assert!(host.shutdown());
}

// covers: C43, C87, C88
#[test]
fn switching_off_inside_our_load_leaves_an_app_another_sender_loads_on_alone() {
    // Their LOAD has arrived and the device has not said so yet.
    let theirs = || Command::AppMedia(Some("http://192.0.2.9/elsewhere".to_owned()));
    let mut wrong = Vec::new();
    for (reloads, quits, is_theirs) in [
        (false, false, true),
        (true, false, true),
        (false, true, true),
        (true, true, true),
        (false, false, false),
        (true, false, false),
        (false, true, false),
    ] {
        let mut load_script = vec![OnLoad::Ignore];
        if reloads {
            load_script.insert(0, OnLoad::Play);
        }
        let loads = load_script.len();
        let device = FakeDevice::start(Behavior {
            load_script,
            ..Behavior::default()
        });
        let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
        let (_feed, reader) = ring();
        host.start(target(A, &device), 48_000, Metadata::default(), reader)
            .expect("starts");
        if reloads {
            wait_for(&host, Duration::from_secs(10), started(A));
            host.resync();
        }
        assert!(device.wait_for_count("LOAD", loads, Duration::from_secs(10)));
        if is_theirs {
            device.send(theirs());
        }
        thread::sleep(Duration::from_millis(200));
        if !quits {
            host.stop();
            wait_for(&host, Duration::from_secs(10), ended(A));
        }
        assert!(host.shutdown());
        assert!(device.wait_for_hangup(Duration::from_secs(10)));
        let app_stops = device.payloads(NS_RECEIVER, "STOP").len();
        let media_stops = device.payloads(NS_MEDIA, "STOP").len();
        if app_stops != usize::from(!is_theirs) || (is_theirs && media_stops > 0) {
            wrong.push(format!(
                "reloads {reloads}, quits {quits}, theirs {is_theirs}: \
                 {app_stops} STOPs of the app, {media_stops} of its media"
            ));
        }
        device.join();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C43, C87
#[test]
fn a_load_that_ends_ours_while_we_ask_before_stopping_spares_an_app_that_lists_no_film() {
    let idle = json!([{"mediaSessionId": 2, "playerState": "IDLE"}]);
    let mut wrong = Vec::new();
    for (ended_by, lists) in [
        ("LOAD_CANCELLED", Some(json!([]))),
        ("LOAD_CANCELLED", Some(idle.clone())),
        ("LOAD_CANCELLED", None),
        ("INTERRUPTED", Some(json!([]))),
        ("INTERRUPTED", Some(idle)),
        ("INTERRUPTED", None),
    ] {
        let cancelled = ended_by == "LOAD_CANCELLED";
        let device = FakeDevice::start(Behavior {
            on_load: if cancelled {
                OnLoad::Ignore
            } else {
                OnLoad::NeverPlay
            },
            on_media_status: OnMediaStatus::Ignore,
            ..Behavior::default()
        });
        let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
        let (_feed, reader) = ring();
        host.start(target(A, &device), 48_000, Metadata::default(), reader)
            .expect("starts");
        assert!(device.wait_for("LOAD", Duration::from_secs(10)));
        thread::sleep(Duration::from_millis(200));
        host.stop();
        let mut asked = Vec::new();
        let until = Instant::now() + Duration::from_secs(10);
        while asked.is_empty() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
            asked = device.payloads(NS_MEDIA, "GET_STATUS");
        }
        let probe = asked.first().expect("asked before the STOP")["requestId"].clone();
        let end = if cancelled {
            let load = device.payloads(NS_MEDIA, "LOAD")[0]["requestId"].clone();
            let reply = json!({"type": ended_by, "requestId": load});
            json_message("transport-1", "*", NS_MEDIA, reply)
        } else {
            media_status("transport-1", 0, 1, "IDLE", Some(ended_by))
        };
        device.send(Command::Send(end));
        if let Some(lists) = &lists {
            let reply = json!({"type": "MEDIA_STATUS", "requestId": probe, "status": lists});
            let reply = json_message("transport-1", "*", NS_MEDIA, reply);
            device.send(Command::Send(reply));
        }
        wait_for(&host, Duration::from_secs(10), ended(A));
        assert!(host.shutdown());
        assert!(device.wait_for_hangup(Duration::from_secs(10)));
        let stops =
            device.payloads(NS_RECEIVER, "STOP").len() + device.payloads(NS_MEDIA, "STOP").len();
        if stops > 0 {
            wrong.push(format!("{ended_by}, answered {lists:?}: {stops} STOPs"));
        }
        device.join();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C87, C88
#[test]
fn quitting_inside_our_load_stops_an_app_that_answers_nothing() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::NeverPlay,
        on_media_status: OnMediaStatus::Ignore,
        answer_media_stop: false,
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(device.wait_for("LOAD", Duration::from_secs(10)));
    thread::sleep(Duration::from_millis(200));
    assert!(host.shutdown());
    assert!(device.wait_for_hangup(Duration::from_secs(10)));
    assert_eq!(device.payloads(NS_RECEIVER, "STOP").len(), 1);
    device.join();
}

// Partly C141: a channel that dies while the host is Quiet and finds our
// app gone from an idle device ends the session as Quiet, with no LAUNCH.
#[test]
fn an_outage_while_quiet_that_finds_our_app_gone_does_not_relaunch() {
    let backdrop = json!({
        "appId": "E8C28D3C", "sessionId": "idle-1", "transportId": "idle-1", "isIdleScreen": true,
    });
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    host.set_quiet(true);
    device.send(Command::SetApps(vec![backdrop]));
    device.send(Command::DropConnection);
    let events = wait_for(&host, Duration::from_secs(10), ended(A));
    assert!(
        events.iter().any(|event| matches!(
            event,
            HostEvent::Ended {
                end: SessionEnd::Failed(SessionError::Launch(LaunchError::Quiet)),
                ..
            }
        )),
        "{events:?}"
    );
    assert_eq!(device.payloads(NS_RECEIVER, "LAUNCH").len(), 1);
    assert!(host.shutdown());
}

// Partly C80: a start that begins while events are held still reports its
// connect retries once the host polls again, after the held events.
#[test]
fn connect_retries_follow_events_held_when_the_start_began() {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    wait_for(&host, Duration::from_secs(10), started(A));
    for _ in 0..MAX_HOST_EVENTS + 16 {
        host.set_volume(f64::NAN);
    }
    thread::sleep(Duration::from_millis(500));
    // The outbox is full, so this session's end is held.
    host.stop();
    thread::sleep(Duration::from_millis(500));
    let closed = common::refused_address();
    let (_feed, reader) = ring();
    let unreachable = CastTarget {
        id: B,
        addresses: vec![closed],
        group: None,
        records: None,
    };
    host.start(unreachable, 48_000, Metadata::default(), reader)
        .expect("starts");
    let events = wait_for(&host, Duration::from_secs(15), |event| {
        matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::ConnectFailed { .. },
                ..
            }
        )
    });
    let ended_a = events
        .iter()
        .position(|event| matches!(event, HostEvent::Ended { device, .. } if *device == A));
    assert!(
        ended_a.is_some_and(|index| index + 1 < events.len()),
        "{events:?}"
    );
    host.stop();
    wait_for(&host, Duration::from_secs(3), ended(B));
    assert!(host.shutdown());
    device.join();
}

/// The destinations of the sender's `CLOSE` messages, in order.
fn closes(device: &FakeDevice) -> Vec<String> {
    device
        .received()
        .into_iter()
        .filter(|(_, namespace, payload)| namespace == NS_CONNECTION && payload["type"] == "CLOSE")
        .map(|(destination, _, _)| destination)
        .collect()
}

// covers: C87, C88
#[test]
fn a_stop_or_a_quit_during_a_launch_sends_no_stop_and_only_the_platform_close() {
    let silent = FakeDevice::start(Behavior {
        on_launch: OnLaunch::Ignore,
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &silent), 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(silent.wait_for("LAUNCH", Duration::from_secs(10)));
    host.stop();
    wait_for(&host, Duration::from_secs(5), ended(A));
    assert!(silent.wait_for("CLOSE", Duration::from_secs(3)));
    assert_eq!(closes(&silent), [PLATFORM]);

    let (_feed, reader) = ring();
    host.start(target(A, &silent), 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(silent.wait_for_count("LAUNCH", 2, Duration::from_secs(10)));
    assert!(host.shutdown());
    assert!(silent.wait_for_count("CLOSE", 2, Duration::from_secs(3)));
    assert_eq!(closes(&silent), [PLATFORM, PLATFORM]);
    assert!(silent.payloads(NS_RECEIVER, "STOP").is_empty());
    assert!(silent.payloads(NS_MEDIA, "STOP").is_empty());
    silent.join();
}

fn certificate_changes(events: &[HostEvent]) -> Vec<(Fingerprint, Fingerprint)> {
    events
        .iter()
        .filter_map(|event| match event {
            HostEvent::Session {
                event: SessionEvent::CertificateChanged { before, after },
                ..
            } => Some((*before, *after)),
            _ => None,
        })
        .collect()
}

// covers: C21
#[test]
fn a_certificate_seen_only_by_a_failed_start_is_not_recorded() {
    let first = FakeDevice::start(Behavior::default());
    let refuses = FakeDevice::start(Behavior {
        on_load: OnLoad::Error("LOAD_FAILED", json!({})),
        ..Behavior::default()
    });
    let last = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let mut events = Vec::new();
    for device in [&first, &refuses, &last] {
        let (_feed, reader) = ring();
        host.start(target(A, device), 48_000, Metadata::default(), reader)
            .expect("starts");
        if !std::ptr::eq(device, &refuses) {
            events.extend(wait_for(&host, Duration::from_secs(10), started(A)));
            host.stop();
        }
        events.extend(wait_for(&host, Duration::from_secs(15), ended(A)));
    }
    assert_eq!(
        certificate_changes(&events),
        [(
            Fingerprint::of(&first.certificate_der),
            Fingerprint::of(&last.certificate_der)
        )],
        "{events:?}"
    );
    assert!(host.shutdown());
    for device in [first, refuses, last] {
        device.join();
    }
}

// covers: C105
#[test]
fn a_failed_start_handed_a_level_reports_only_its_end() {
    let device = FakeDevice::start(Behavior {
        on_load: OnLoad::Error("LOAD_FAILED", json!({})),
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (_feed, reader) = ring();
    host.start(target(A, &device), 48_000, Metadata::default(), reader)
        .expect("starts");
    host.set_volume(0.4);
    let mut events = wait_for(&host, Duration::from_secs(15), ended(A));
    thread::sleep(Duration::from_millis(300));
    events.extend(std::iter::from_fn(|| host.poll_event()));
    let failed = events
        .iter()
        .filter(|event| matches!(event, HostEvent::CommandFailed { .. }));
    assert_eq!(failed.count(), 0, "{events:?}");
    assert!(host.shutdown());
    device.join();
}

// covers: C21, C117
#[test]
fn a_device_back_with_a_new_certificate_is_logged_once_and_still_plays() {
    let device = FakeDevice::start(Behavior {
        new_certificate_each_connection: true,
        ..Behavior::default()
    });
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let mut events = Vec::new();
    for _ in 0..2 {
        let (_feed, reader) = ring();
        host.start(target(A, &device), 48_000, Metadata::default(), reader)
            .expect("starts");
        events.extend(wait_for(&host, Duration::from_secs(10), started(A)));
        host.stop();
        events.extend(wait_for(&host, Duration::from_secs(15), ended(A)));
    }
    let certificates = device.certificates.lock().expect("certificates").clone();
    assert_eq!(certificates.len(), 2);
    assert_eq!(
        certificate_changes(&events),
        [(
            Fingerprint::of(&certificates[0]),
            Fingerprint::of(&certificates[1])
        )],
        "the first sight is recorded silently, the change once: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, HostEvent::Started { .. }))
            .count(),
        2,
        "the changed certificate never blocks the session"
    );
    assert!(host.shutdown());
    device.join();
}

// covers: C21, C117
#[test]
fn a_certificate_changed_across_a_relaunch_is_logged() {
    let device = FakeDevice::start(Behavior {
        new_certificate_each_connection: true,
        ..Behavior::default()
    });
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cast-fingerprints-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut events = Vec::new();
    for _ in 0..2 {
        let (book, error) = open_book(&path);
        assert!(error.is_none(), "{error:?}");
        let mut host = CastHost::with_fingerprints(DeviceMemory::default(), book).expect("worker");
        let (_feed, reader) = ring();
        host.start(target(A, &device), 48_000, Metadata::default(), reader)
            .expect("starts");
        events.extend(wait_for(&host, Duration::from_secs(10), started(A)));
        host.stop();
        events.extend(wait_for(&host, Duration::from_secs(15), ended(A)));
        assert!(host.shutdown());
    }
    let certificates = device.certificates.lock().expect("certificates").clone();
    assert_eq!(
        certificate_changes(&events),
        [(
            Fingerprint::of(&certificates[0]),
            Fingerprint::of(&certificates[1])
        )],
        "the second launch knows the first one's certificate: {events:?}"
    );
    let _ = std::fs::remove_file(&path);
    device.join();
}

// covers: C21
#[test]
fn a_certificates_file_that_cant_be_read_starts_an_empty_book_with_its_error() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "cast-fingerprints-unread-{}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let (_, missing) = open_book(&path);
    assert!(missing.is_none(), "a first launch has no file: {missing:?}");
    std::fs::write(&path, "x".repeat(200)).expect("writes");
    let (mut book, unread) = open_book(&path);
    let unread = unread.expect("an error").to_string();
    assert!(unread.contains(&"x".repeat(80)), "{unread}");
    assert!(
        !unread.contains(&"x".repeat(81)),
        "the line is cut: {unread}"
    );
    let fingerprint = Fingerprint([7; 32]);
    assert_eq!(book.record(A, fingerprint), FingerprintChange::First);
    let (mut reopened, error) = open_book(&path);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(reopened.record(A, fingerprint), FingerprintChange::Same);
    let _ = std::fs::remove_file(&path);
}

// covers: C21
#[test]
fn a_certificates_file_with_crlf_endings_and_blank_lines_reads() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("cast-fingerprints-crlf-{}.txt", std::process::id()));
    let fingerprint = Fingerprint([9; 32]);
    std::fs::write(&path, format!("\r\n{A} {fingerprint}\r\n  \r\n")).expect("writes");
    let (mut book, error) = open_book(&path);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(book.record(A, fingerprint), FingerprintChange::Same);
    let _ = std::fs::remove_file(&path);
}

// covers: C21
#[test]
fn a_certificates_file_that_cant_be_written_is_reported_once() {
    let reports = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reports);
    let (book, _) = FingerprintBook::open(
        "cast-certificates.txt".into(),
        |_| Err(std::io::ErrorKind::NotFound.into()),
        |_, _| Err(std::io::Error::other("locked")),
    );
    let mut book = book.on_save_error(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(
        book.record(A, Fingerprint([1; 32])),
        FingerprintChange::First
    );
    let before = Fingerprint([1; 32]);
    assert_eq!(
        book.record(A, Fingerprint([2; 32])),
        FingerprintChange::Changed { before }
    );
    assert_eq!(reports.load(Ordering::SeqCst), 1);
}

// covers: C21
#[test]
fn a_slow_certificates_write_holds_up_no_other_session() {
    let first = FakeDevice::start(Behavior::default());
    let second = FakeDevice::start(Behavior::default());
    let (entered, writing) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let written = Arc::new(Mutex::new(Vec::new()));
    let saved = Arc::clone(&written);
    let mut slow = true;
    let (book, _) = FingerprintBook::open(
        "cast-certificates.txt".into(),
        |_| Err(std::io::ErrorKind::NotFound.into()),
        move |_, bytes| {
            if std::mem::take(&mut slow) {
                let _ = entered.send(());
                let _ = released.recv();
            }
            let text = String::from_utf8_lossy(bytes).into_owned();
            saved.lock().expect("written").push(text);
            Ok(())
        },
    );
    let book = Arc::new(Mutex::new(book));
    let start = |id: DeviceId, device: &FakeDevice| {
        let config = SessionConfig {
            addresses: vec![device.address],
            format: StreamFormat::wav(48_000).expect("rate"),
            metadata: Metadata::default(),
            artwork: None,
            group: None,
            records: None,
            fingerprints: Some(Fingerprints {
                id,
                book: Arc::clone(&book),
            }),
            auth: None,
        };
        thread::spawn(move || {
            let (feed, reader) = ring();
            let selected = Arc::new(AtomicBool::new(true));
            let session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
            (session, feed)
        })
    };
    let slow_start = start(A, &first);
    writing
        .recv_timeout(Duration::from_secs(15))
        .expect("the first start writes the book");
    let other_start = start(B, &second);
    let waited = Instant::now();
    while !other_start.is_finished() && waited.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(10));
    }
    let not_held_up = other_start.is_finished();
    let _ = release.send(());
    let (slow_session, _slow_feed) = slow_start.join().expect("first start");
    let (other_session, _other_feed) = other_start.join().expect("second start");
    assert!(
        not_held_up,
        "the second device's start waited for the first one's write"
    );
    let last = written.lock().expect("written").last().cloned();
    let last = last.expect("a write");
    assert!(
        last.contains(&A.to_string()) && last.contains(&B.to_string()),
        "the newest book is written last: {last:?}"
    );
    slow_session.stop();
    other_session.stop();
    first.join();
    second.join();
}

// covers: C21
#[test]
fn a_certificates_write_that_panics_leaves_the_file_to_the_next_record() {
    let written = Arc::new(Mutex::new(Vec::new()));
    let saved = Arc::clone(&written);
    let mut panics = true;
    let (book, _) = FingerprintBook::open(
        "cast-certificates.txt".into(),
        |_| Err(std::io::ErrorKind::NotFound.into()),
        move |_, bytes| {
            assert!(!std::mem::take(&mut panics), "a test panic in the writer");
            let text = String::from_utf8_lossy(bytes).into_owned();
            saved.lock().expect("written").push(text);
            Ok(())
        },
    );
    let book = Mutex::new(book);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        FingerprintBook::record_in(&book, A, Fingerprint([1; 32]))
    }));
    assert!(panicked.is_err());
    assert_eq!(
        FingerprintBook::record_in(&book, B, Fingerprint([2; 32])),
        FingerprintChange::First
    );
    let last = written.lock().expect("written").last().cloned();
    let last = last.expect("the later record is written");
    assert!(
        last.contains(&A.to_string()) && last.contains(&B.to_string()),
        "{last:?}"
    );
}

fn open_book(path: &std::path::Path) -> (FingerprintBook, Option<std::io::Error>) {
    FingerprintBook::open(
        path.to_path_buf(),
        |path| std::fs::read(path),
        |path, bytes| std::fs::write(path, bytes),
    )
}
