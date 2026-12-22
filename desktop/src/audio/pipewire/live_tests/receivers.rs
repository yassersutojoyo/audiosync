//! The whole system's capture into the network senders, heard by the mock
//! receivers of the airplay and cast crates' own tests (compiled in from
//! their tests/common folders): a fake AirPlay 1 receiver on loopback
//! sockets that takes PCM, and a fake Cast device that fetches the WAV
//! stream. Runs with the other live tests, on the default sink `as-a`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use audiosync_airplay::audio::{FRAMES_PER_PACKET, read_pcm_payload};
use audiosync_airplay::sender::{Sender, SenderConfig, SpeakerOptions, SpeakerState};
use audiosync_airplay::volume::Volume;
use audiosync_cast::audio::audio_ring;
use audiosync_cast::discovery::DeviceId;
use audiosync_cast::host::{CastHost, CastTarget, DeviceMemory, HostEvent};
use audiosync_cast::media::Metadata;
use audiosync_core::eq::equalizer;
use audiosync_core::ring::Ring;

use super::{detached, kill, set_default, tone};
use crate::audio::SESSION_RATE;
use crate::audio::airplay::FeedSlot;
use crate::audio::backend::CastStatus;
use crate::audio::capture::Feeds;
use crate::audio::cast::{CastFeed, CastSpeakers, HostLink};
use crate::audio::cast_address::CastAddress;
use crate::audio::controller::{CaptureHandle, CaptureState};
use crate::audio::pipewire::{graph, stream};
use crate::debug_log::DebugLog;

#[path = "../../../../../airplay/tests/common/mod.rs"]
mod airplay_mock;
#[path = "../../../../../cast/tests/common/mod.rs"]
mod cast_mock;

use airplay_mock::net::{Events, NetReceiver};
use cast_mock::waking_tv::WakingTv;
use cast_mock::{FakeDevice, http};

/// A receiver that takes PCM only, so what it got can be read back.
const PCM_TXT: &[&str] = &[
    "txtvers=1",
    "ch=2",
    "cn=0",
    "et=0",
    "sr=44100",
    "ss=16",
    "tp=UDP",
    "md=0,1,2",
];

const LONG: Duration = Duration::from_secs(20);

/// A tenth of full scale: well above dither, well below the tone.
const AUDIBLE: i16 = 3277;

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    done()
}

/// The loudest sample in the PCM packets the AirPlay receiver got.
fn airplay_peak(receiver: &NetReceiver) -> i16 {
    let log = receiver.log();
    let mut frames = [[0_i16; 2]; FRAMES_PER_PACKET];
    log.audio
        .iter()
        .filter(|packet| packet.payload.len() == FRAMES_PER_PACKET * 4)
        .map(|packet| {
            read_pcm_payload(&packet.payload, &mut frames);
            frames
                .as_flattened()
                .iter()
                .map(|s| s.saturating_abs())
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
}

/// The loudest sample in the WAV streams the Cast device fetched.
fn cast_peak(device: &FakeDevice) -> i16 {
    device
        .fetches()
        .iter()
        .map(|fetch| {
            let body = http::chunks(&fetch.body).concat();
            let Some(data) = body.windows(4).position(|tag| tag == b"data") else {
                return 0;
            };
            body.get(data + 8..)
                .unwrap_or_default()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| i16::from_le_bytes(*bytes).saturating_abs())
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sink as-a"]
fn the_whole_system_reaches_mock_airplay_and_cast_receivers() {
    set_default("as-a");
    let (sender, input) = Sender::start(SenderConfig::default()).expect("the AirPlay sender");
    let airplay_feed = FeedSlot::new(input);
    let mut cast_feed = CastFeed::new();
    let (writer, reader) = audio_ring(48_000);
    assert!(
        cast_feed.hand(Some(writer)),
        "the Cast writer is handed over"
    );

    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(graph::Filter::Except(std::process::id())),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds {
            airplay: airplay_feed.lease(),
            cast: cast_feed.slot().lease(),
            calibration: None,
        },
    )
    .unwrap();

    let airplay = NetReceiver::start(airplay_mock::net::Behavior::default());
    let device = airplay.device(1, PCM_TXT);
    let key = device.key.clone();
    let _counters = sender.add_speaker(device, SpeakerOptions::new(Volume::Db(0.0)));
    let mut events = Events::default();
    let playing = events.wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing);
    assert!(
        playing.is_some(),
        "AirPlay never played: {:?}",
        events.of(&key)
    );

    let cast = FakeDevice::start(cast_mock::Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("the Cast worker");
    let target = CastTarget {
        id: DeviceId([0xC5; 16]),
        addresses: vec![cast.address],
        group: None,
        records: None,
    };
    host.start(target, SESSION_RATE, Metadata::default(), reader)
        .expect("the Cast session starts");
    let mut cast_events = Vec::new();
    let started = wait_until(LONG, || {
        while let Some(event) = host.poll_event() {
            cast_events.push(event);
        }
        cast_events
            .iter()
            .any(|event| matches!(event, HostEvent::Started { .. }))
    });
    assert!(started, "Cast never started: {cast_events:?}");

    let quiet_airplay = airplay_peak(&airplay);
    let quiet_cast = cast_peak(&cast);
    assert!(
        quiet_airplay <= AUDIBLE && quiet_cast <= AUDIBLE,
        "audible before the tone: AirPlay peak {quiet_airplay}, Cast peak {quiet_cast}"
    );
    let path = tone("receivers", 440.0, 0.5, 30.0);
    let app = detached(&format!("pw-play --latency 1024 {}", path.display()));
    let airplay_heard = wait_until(LONG, || {
        events.drain(&sender);
        airplay_peak(&airplay) > AUDIBLE
    });
    let cast_heard = wait_until(LONG, || {
        while host.poll_event().is_some() {}
        cast_peak(&cast) > AUDIBLE
    });
    let state = capture.state();
    kill(app);
    drop(capture);
    host.stop();
    assert!(
        airplay_heard,
        "AirPlay peak {} (before the tone {quiet_airplay}), {} packets",
        airplay_peak(&airplay),
        airplay.log().audio.len()
    );
    assert!(
        cast_heard,
        "Cast peak {} (before the tone {quiet_cast}), fetches {}",
        cast_peak(&cast),
        cast.fetches().len()
    );
    assert_eq!(state, CaptureState::Running);
}

/// The app's own speaker list and sender, as on Windows and Linux: the
/// `LAUNCH` wakes a TV that slept at 30 and comes up at 100. Needs no daemon,
/// so it runs with the unit tests.
// covers: C104, C105
#[test]
fn a_tv_that_wakes_louder_is_first_heard_at_the_level_its_slider_shows() {
    let mut wrong = Vec::new();
    for (own, zone, first_sound, slider) in [
        (Some(40.0), 100.0, 0.4, 40.0),
        (Some(80.0), 50.0, 0.4, 80.0),
        (None, 100.0, 0.3, 30.0),
    ] {
        let mut tv = WakingTv::asleep_at(0.3, "attenuation");
        let link = HostLink::without_discovery().expect("the Cast worker");
        let mut cast = CastSpeakers::new(Box::new(link), DebugLog::default());
        cast.set_probe(|_| true);
        let address = CastAddress::parse(&tv.device.address.to_string()).expect("an address");
        let id = address.device_id().to_string();
        cast.add_address(address);
        cast.set_zones(BTreeMap::from([(id.clone(), zone)]));
        if let Some(own) = own {
            cast.set_volume(&id, own);
        }
        assert_eq!(cast.set_enabled(&id, true), Ok(()));
        cast.set_streaming(true);
        let launched = wait_until(LONG, || {
            cast.poll();
            tv.device.types().iter().any(|kind| kind == "LAUNCH")
        });
        assert!(launched, "the TV was never woken");
        tv.wakes_at(1.0);
        tv.answers_load();
        std::thread::sleep(Duration::from_millis(300));
        let heard_at = tv.plays();
        let row = |cast: &CastSpeakers| {
            let mut rows = cast.speakers().into_iter();
            rows.find(|row| row.id == id).expect("the TV's row")
        };
        let known = wait_until(LONG, || {
            cast.poll();
            row(&cast).status == CastStatus::Playing
        });
        assert!(known, "the TV never played: {:?}", row(&cast));
        wait_until(Duration::from_millis(500), || {
            cast.poll();
            false
        });
        let shown = row(&cast).volume;
        let measured = format!(
            "own {own:?} in a zone at {zone}: first heard at {heard_at}, slider {shown:.0}"
        );
        println!("{measured}");
        if (heard_at - first_sound).abs() > 1e-9 || (shown - slider).abs() > 1e-9 {
            wrong.push(measured);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
