//! The AirPlay 2 path through the sender's driver over loopback sockets,
//! with the switch on and the AirPlay 2 limit lowered to one session, so a
//! second speaker shows how a refused one waits for a place (P169, P204);
//! the path switch after an AirPlay 1 refusal (P2), and TEARDOWN at
//! shutdown.

mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use audiosync_airplay::discovery::{
    BrowseEvent, Browser, Device, DeviceId, DeviceKey, ScopedAddr, ServiceKind, ServiceRecord,
};
use audiosync_airplay::error::{ErrorKind, UnsupportedReason, UserReason};
use audiosync_airplay::homekit::HomeKitCredentials;
use audiosync_airplay::pairing::PairingEvent;
use audiosync_airplay::secret::Secret;
use audiosync_airplay::sender::{
    ReceiverEvent, Sender, SenderConfig, SenderEvent, SpeakerEvent, SpeakerOptions, SpeakerState,
};
use audiosync_airplay::targets::{Member, Target, TargetId, TargetKind};
use audiosync_airplay::volume::Volume;

use common::ap2::{Ap2Server, FakeAp2};
use common::hap::Answer;
use common::net::{Behavior, Events, HostAudio, NetReceiver, serial, wait_until};

const LONG: Duration = Duration::from_secs(15);
/// What a second of the retry schedule (P142) lasts here, and how long a
/// test watches for a session nothing should start.
const RETRY_UNIT: Duration = Duration::from_millis(100);
const QUIET: Duration = RETRY_UNIT.saturating_mul(10);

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

fn airplay_record(port: u16, id: u8) -> ServiceRecord {
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, id]);
    ServiceRecord {
        kind: ServiceKind::AirPlay,
        instance: format!("Speaker {id}"),
        host: format!("speaker-{id}.local"),
        port,
        txt: [
            "features=0x0,0x10040".to_owned(),
            "flags=0x4".to_owned(),
            "model=Speaker1,1".to_owned(),
            format!("deviceid={device_id}"),
        ]
        .into_iter()
        .map(String::into_bytes)
        .collect(),
        addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
    }
}

fn airplay2_only(server: &Ap2Server, id: u8) -> Device {
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, id]);
    let record = airplay_record(server.address.port(), id);
    Device::from_records(DeviceKey::Id(device_id), None, Some(&record)).expect("device")
}

fn start() -> (Sender, HostAudio) {
    start_with(SenderConfig {
        airplay2_sessions: 1,
        ..SenderConfig::default()
    })
}

fn start_with(config: SenderConfig) -> (Sender, HostAudio) {
    let config = SenderConfig {
        airplay2: true,
        airplay2_device_id: Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]),
        retry_unit: RETRY_UNIT,
        ..config
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    (sender, HostAudio::start(writer))
}

fn options() -> SpeakerOptions {
    SpeakerOptions::new(Volume::Db(-20.0))
}

fn errors(events: &Events, key: &DeviceKey) -> Vec<ErrorKind> {
    events
        .of(key)
        .into_iter()
        .filter_map(|event| match event {
            SpeakerEvent::Error(error) => Some(error.error.kind),
            _ => None,
        })
        .collect()
}

struct Replay(Vec<BrowseEvent>);

impl Browser for Replay {
    fn poll_event(&mut self) -> Option<BrowseEvent> {
        (!self.0.is_empty()).then(|| self.0.remove(0))
    }
}

// Kitchen is gone and Den answers at its address, before Den's own records
// say so: nothing is paired, set up or played there.
// covers: P41, P142
#[test]
fn another_receiver_that_answers_at_a_speakers_address_is_let_go_after_info() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    let txt = b"\x1adeviceid=02:00:5E:00:53:3E".to_vec();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[
        ("statusFlags", common::ap2::int(4)),
        ("txtAirPlay", plist::Value::Data(txt)),
    ]));
    let den = Ap2Server::start(fake);
    let port = den.address.port();
    let mut den_before = airplay_record(port, 62);
    den_before.addresses = vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 22)))];
    let (sender, _host) = start();
    let mut events = Events::default();
    sender.start_discovery_with(Box::new(Replay(vec![
        BrowseEvent::Resolved(airplay_record(port, 61)),
        BrowseEvent::Resolved(den_before),
    ])));
    let kitchen = airplay2_only(&den, 61);
    let key = kitchen.key.clone();
    let listed = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Receiver(ReceiverEvent::Appeared(info))
            if info.device.key != key)
    });
    assert!(listed.is_some(), "Den is listed at its former address");
    sender.add_speaker(kitchen, options());
    let failed = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(e) }
            if *k == key && e.error.kind == ErrorKind::Unreachable && e.retry_at.is_some())
    });
    let keys = den.fake().keys();
    assert!(failed.is_some(), "{:?} {keys:?}", events.of(&key));
    assert!(keys.iter().all(|key| key == "GET /info"), "{keys:?}");
    sender.shutdown();
}

// covers: P169
#[test]
fn one_airplay2_session_at_a_time() {
    let _serial = serial();
    let first = Ap2Server::start(FakeAp2::new());
    let second = Ap2Server::start(FakeAp2::new());
    let airplay1 = NetReceiver::start(Behavior::default());
    let (sender, _host) = start();
    let mut events = Events::default();

    let a = airplay2_only(&first, 41);
    let a_key = a.key.clone();
    sender.add_speaker(a, options());
    assert!(
        events
            .wait_state(&sender, &a_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&a_key),
        first.fake().keys()
    );
    assert!(wait_until(LONG, || first
        .fake()
        .keys()
        .contains(&"FLUSH".to_owned())));
    let setup = first.fake().last("SETUP session").cloned().expect("SETUP");
    let body = common::ap2::read_dict(&setup.body).expect("plist");
    assert_eq!(
        body.get("deviceID").and_then(plist::Value::as_string),
        Some("12:20:30:40:50:60")
    );
    // The event connection answers the receiver's request.
    assert!(wait_until(LONG, || !first.event_answers().is_empty()));
    let answer = first.event_answers()[0].clone();
    assert_eq!(answer.code, 200);
    assert_eq!(answer.headers.get("CSeq"), Some("1"));
    assert_eq!(answer.headers.get("Server"), Some("AirTunes/fake"));

    // A second AirPlay 2 speaker is refused without a connection.
    let b = airplay2_only(&second, 42);
    let b_key = b.key.clone();
    sender.add_speaker(b, options());
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );
    assert_eq!(
        errors(&events, &b_key),
        vec![ErrorKind::Unsupported(
            UnsupportedReason::TooManyAirPlay2Sessions
        )]
    );
    assert_eq!(
        UnsupportedReason::TooManyAirPlay2Sessions.to_string(),
        "too many AirPlay 2 speakers"
    );
    assert_eq!(second.fake().connections, 0);

    // An AirPlay 1 speaker still plays, and the first session goes on.
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 43]);
    let raop = airplay1.record(43, PCM_TXT);
    let c = Device::from_records(DeviceKey::Id(device_id), Some(&raop), None).expect("device");
    let c_key = c.key.clone();
    sender.add_speaker(c, options());
    assert!(
        events
            .wait_state(&sender, &c_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&c_key)
    );
    events.drain(&sender);
    assert!(
        errors(&events, &a_key).is_empty(),
        "{:?}",
        events.of(&a_key)
    );
    assert_eq!(first.fake().connections, 1);

    // Shutdown tears the AirPlay 2 session down: stream, then session.
    sender.shutdown();
    assert!(
        wait_until(LONG, || {
            first
                .fake()
                .keys()
                .iter()
                .filter(|key| *key == "TEARDOWN")
                .count()
                == 2
        }),
        "{:?}",
        first.fake().keys()
    );
}

// covers: P169
#[test]
fn the_first_speaker_refused_gets_the_airplay2_place_next() {
    let _serial = serial();
    let running = Ap2Server::start(FakeAp2::new());
    let early = Ap2Server::start(FakeAp2::new());
    let late = Ap2Server::start(FakeAp2::new());
    let (sender, _host) = start();
    let mut events = Events::default();
    let playing = |events: &mut Events, key: &DeviceKey| {
        events
            .wait_state(&sender, key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some()
    };

    let a = airplay2_only(&running, 41);
    let a_key = a.key.clone();
    sender.add_speaker(a, options());
    assert!(playing(&mut events, &a_key), "{:?}", events.of(&a_key));
    // Refused first, though its key sorts after the one refused next.
    let first = airplay2_only(&early, 50);
    let second = airplay2_only(&late, 45);
    let (first_key, second_key) = (first.key.clone(), second.key.clone());
    for (device, key) in [(first, &first_key), (second, &second_key)] {
        sender.add_speaker(device, options());
        assert!(
            events
                .wait_state(&sender, key, 1, LONG, |s| *s == SpeakerState::Failed)
                .is_some(),
            "{:?}",
            events.of(key)
        );
    }
    sender.remove_speaker(&a_key);
    assert!(
        playing(&mut events, &first_key),
        "{:?}",
        events.of(&first_key)
    );
    assert_eq!(late.fake().connections, 0);
    sender.shutdown();
}

// covers: P2
#[test]
fn airplay1_refusal_moves_to_airplay2() {
    let _serial = serial();
    let mut behavior = Behavior::default();
    behavior.status.insert("ANNOUNCE".to_owned(), 403);
    let airplay1 = NetReceiver::start(behavior);
    let server = Ap2Server::start(FakeAp2::new());
    let (sender, _host) = start();
    let mut events = Events::default();

    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 44]);
    let raop = airplay1.record(44, PCM_TXT);
    let airplay = airplay_record(server.address.port(), 44);
    let device = Device::from_records(DeviceKey::Id(device_id), Some(&raop), Some(&airplay))
        .expect("device");
    let key = device.key.clone();
    sender.add_speaker(device, options());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    assert_eq!(errors(&events, &key), vec![ErrorKind::Refused]);
    assert!(wait_until(LONG, || server
        .fake()
        .keys()
        .contains(&"FLUSH".to_owned())));
    sender.shutdown();
}

// The error the host hears carries a retry time, and the retry plays
// with nothing asked of the user.
// covers: P2, P142
#[test]
fn an_airplay1_attempt_the_receiver_cannot_take_reports_a_retry_and_plays_over_airplay2() {
    let _serial = serial();
    let airplay1 = NetReceiver::start(Behavior {
        public: Some("OPTIONS, GET_PARAMETER, SET_PARAMETER, POST, GET".to_owned()),
        ..Behavior::default()
    });
    let server = Ap2Server::start(FakeAp2::new());
    let (sender, _host) = start();
    let mut events = Events::default();

    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 46]);
    let raop = airplay1.record(46, PCM_TXT);
    let airplay = airplay_record(server.address.port(), 46);
    let device = Device::from_records(DeviceKey::Id(device_id), Some(&raop), Some(&airplay))
        .expect("device");
    let key = device.key.clone();
    sender.add_speaker(device, options());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let reported: Vec<_> = events
        .of(&key)
        .into_iter()
        .filter_map(|event| match event {
            SpeakerEvent::Error(error) => Some((error.error.kind, error.retry_at.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(
        reported,
        [(ErrorKind::Unsupported(UnsupportedReason::Methods), true)]
    );
    sender.shutdown();
}

// covers: P2, P61
#[test]
fn an_airplay1_refusal_moves_an_every_time_receiver_to_airplay2_without_pairing() {
    let _serial = serial();
    let mut behavior = Behavior::default();
    behavior.status.insert("ANNOUNCE".to_owned(), 403);
    let airplay1 = NetReceiver::start(behavior);
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x4c),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();

    // A television set to ask for a code every time, listed on both paths.
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 55]);
    let raop = airplay1.record(55, PCM_TXT);
    let mut airplay = airplay_record(server.address.port(), 55);
    for entry in &mut airplay.txt {
        if entry.starts_with(b"flags=") {
            *entry = b"flags=0x4c".to_vec();
        }
    }
    let device = Device::from_records(DeviceKey::Id(device_id), Some(&raop), Some(&airplay))
        .expect("device");
    let key = device.key.clone();
    sender.add_speaker(device, options());
    let asked = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(e) }
            if *k == key && e.error.kind == ErrorKind::PairingRequired)
    });
    assert!(
        asked.is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    std::thread::sleep(QUIET);
    events.drain(&sender);
    // AirPlay 1 refuses, the AirPlay 2 attempt asks for pairing once, and
    // nothing starts a PIN pairing or a retry by itself.
    assert_eq!(
        errors(&events, &key),
        [ErrorKind::Refused, ErrorKind::PairingRequired]
    );
    assert!(retrying(&events, &key).is_empty(), "{:?}", events.of(&key));
    let keys = server.fake().keys();
    assert!(
        !keys.contains(&"POST /pair-pin-start".to_owned()),
        "{keys:?}"
    );
    assert!(!keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    sender.shutdown();
}

// covers: P169
#[test]
fn a_refused_airplay2_speaker_starts_once_the_session_ends() {
    let _serial = serial();
    let first = Ap2Server::start(FakeAp2::new());
    let second = Ap2Server::start(FakeAp2::new());
    let third = Ap2Server::start(FakeAp2::new());
    let (sender, _host) = start();
    let mut events = Events::default();

    let a = airplay2_only(&first, 45);
    let a_key = a.key.clone();
    sender.add_speaker(a, options());
    assert!(
        events
            .wait_state(&sender, &a_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&a_key)
    );

    // Two more are refused while the first plays; the host drops one.
    let b = airplay2_only(&second, 46);
    let b_key = b.key.clone();
    sender.add_speaker(b, options());
    let c = airplay2_only(&third, 47);
    let c_key = c.key.clone();
    sender.add_speaker(c, options());
    for key in [&b_key, &c_key] {
        assert!(
            events
                .wait_state(&sender, key, 1, LONG, |s| *s == SpeakerState::Failed)
                .is_some(),
            "{:?}",
            events.of(key)
        );
    }
    sender.remove_speaker(&c_key);
    assert!(
        events
            .wait_state(&sender, &c_key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The first session ends: the one still wanted takes its place.
    sender.remove_speaker(&a_key);
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );
    assert_eq!(
        errors(&events, &b_key),
        vec![ErrorKind::Unsupported(
            UnsupportedReason::TooManyAirPlay2Sessions
        )]
    );
    assert_eq!(second.fake().connections, 1);
    assert_eq!(third.fake().connections, 0);
    sender.shutdown();
}

// covers: P169
#[test]
fn an_airplay2_session_waiting_for_its_retry_keeps_its_place_until_removed() {
    let _serial = serial();
    let mut busy = FakeAp2::new();
    busy.status.insert("SETUP session".to_owned(), 453);
    let first = Ap2Server::start(busy);
    let second = Ap2Server::start(FakeAp2::new());
    let (sender, _host) = start();
    let mut events = Events::default();

    let a = airplay2_only(&first, 50);
    let a_key = a.key.clone();
    sender.add_speaker(a, options());
    assert!(
        events
            .wait_state(&sender, &a_key, 1, LONG, |s| matches!(
                s,
                SpeakerState::Retrying { .. }
            ))
            .is_some(),
        "{:?}",
        events.of(&a_key)
    );

    // Between its retries the busy session still holds the slot.
    let b = airplay2_only(&second, 51);
    let b_key = b.key.clone();
    sender.add_speaker(b, options());
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );
    assert_eq!(
        errors(&events, &b_key),
        vec![ErrorKind::Unsupported(
            UnsupportedReason::TooManyAirPlay2Sessions
        )]
    );

    // The host drops the busy one: the refused one starts.
    sender.remove_speaker(&a_key);
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );
    assert_eq!(second.fake().connections, 1);
    sender.shutdown();
}

// covers: P169
#[test]
fn a_retry_that_starts_on_airplay1_hands_the_airplay2_place_on() {
    let _serial = serial();
    let mut busy = FakeAp2::new();
    busy.status.insert("SETUP session".to_owned(), 453);
    let first = Ap2Server::start(busy);
    let second = Ap2Server::start(FakeAp2::new());
    let airplay1 = NetReceiver::start(Behavior::default());
    let (sender, _host) = start();
    let mut events = Events::default();

    let a = airplay2_only(&first, 52);
    let a_key = a.key.clone();
    sender.add_speaker(a, options());
    assert!(
        events
            .wait_state(&sender, &a_key, 1, LONG, |s| matches!(
                s,
                SpeakerState::Retrying { .. }
            ))
            .is_some(),
        "{:?}",
        events.of(&a_key)
    );
    let b = airplay2_only(&second, 53);
    let b_key = b.key.clone();
    sender.add_speaker(b, options());
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );

    // The retrying speaker now advertises AirPlay 1 too, so its next start
    // runs there and no longer holds the AirPlay 2 place.
    let raop = airplay1.record(52, PCM_TXT);
    let airplay = airplay_record(first.address.port(), 52);
    let both = Device::from_records(a_key.clone(), Some(&raop), Some(&airplay)).expect("device");
    sender.add_speaker(both, options());
    assert!(
        events
            .wait_state(&sender, &a_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&a_key)
    );
    assert!(
        events
            .wait_state(&sender, &b_key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&b_key)
    );
    assert_eq!(second.fake().connections, 1);
    sender.shutdown();
}

// covers: P5, P152
#[test]
fn homekit_credentials_and_the_device_id_persist_through_the_host() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x80),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    sender.set_airplay2_device_id([0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F]);
    let mut events = Events::default();

    // A password pairing hands its credentials to the host.
    let device = airplay2_only(&server, 48);
    let key = device.key.clone();
    let mut with_password = options();
    with_password.password = Some(Secret::new("3939".to_owned()));
    sender.add_speaker(device.clone(), with_password);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let stored = events
        .of(&key)
        .into_iter()
        .find_map(|event| match event {
            SpeakerEvent::HomeKitPaired(credentials) => Some(credentials),
            _ => None,
        })
        .expect("the credentials reach the host");
    assert!(!format!("{stored:?}").contains("seed"));
    let setup = server.fake().last("SETUP session").cloned().expect("SETUP");
    let body = common::ap2::read_dict(&setup.body).expect("plist");
    assert_eq!(
        body.get("deviceID").and_then(plist::Value::as_string),
        Some("0A:0B:0C:0D:0E:0F")
    );
    sender.shutdown();

    // A new sender, as after a relaunch: the stored credentials verify, and
    // no pair-setup goes out.
    server.fake().requests.clear();
    let (sender, _host) = start();
    let mut events = Events::default();
    let mut stored_options = options();
    stored_options.homekit_credentials = Some(stored);
    sender.add_speaker(device, stored_options);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    sender.shutdown();
}

// covers: P154, P235
#[test]
fn rejected_homekit_credentials_stay_and_the_next_start_never_sends_the_password() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x80),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 49);
    let key = device.key.clone();
    let with_password = || {
        let mut options = options();
        options.password = Some(Secret::new("3939".to_owned()));
        options
    };
    sender.add_speaker(device.clone(), with_password());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The receiver forgets AudioSync, so the verification fails.
    server.fake().hap.paired.clear();
    sender.add_speaker(device.clone(), with_password());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    assert_eq!(errors(&events, &key), vec![ErrorKind::PairingRequired]);
    assert_eq!(
        credential_events(&events, &key).len(),
        1,
        "only the first pairing's credentials; nothing asks the host to delete them"
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The next start verifies again: a turn-down proves nothing, so the
    // password never goes to whoever answers (P235).
    server.fake().requests.clear();
    sender.add_speaker(device, with_password());
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    assert_eq!(
        errors(&events, &key),
        vec![ErrorKind::PairingRequired, ErrorKind::PairingRequired]
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    sender.shutdown();
}

// A back-off from pair-verify keeps the credentials and holds the retry
// for the seconds it names; error 2 turns them down, and they stay.
// covers: P142, P154
#[test]
fn a_verify_back_off_keeps_the_credentials_and_delays_the_retry() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x80),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 50);
    let key = device.key.clone();
    let with_password = || {
        let mut options = options();
        options.password = Some(Secret::new("3939".to_owned()));
        options
    };
    sender.add_speaker(device.clone(), with_password());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    {
        let mut fake = server.fake();
        fake.hap
            .answers
            .push((("/pair-verify", 1), Answer::Error(3)));
        fake.hap.back_off = Some(30);
    }
    let before = Instant::now();
    sender.add_speaker(device.clone(), with_password());
    let retrying = events.wait_state(&sender, &key, 1, LONG, |s| {
        matches!(s, SpeakerState::Retrying { .. })
    });
    let after = Instant::now();
    assert!(retrying.is_some(), "{:?}", events.of(&key));
    let at = events
        .of(&key)
        .into_iter()
        .find_map(|event| match event {
            SpeakerEvent::State(SpeakerState::Retrying { at }) => Some(at),
            _ => None,
        })
        .expect("retrying");
    assert!(at >= before + Duration::from_secs(30), "{:?}", at - before);
    assert!(at <= after + Duration::from_secs(30), "{:?}", at - after);
    assert_eq!(errors(&events, &key), vec![ErrorKind::PairingFailed]);
    // Hosts read the reason, which must not ask the user to pair again.
    let reasons: Vec<UserReason> = events
        .of(&key)
        .into_iter()
        .filter_map(|event| match event {
            SpeakerEvent::Error(error) => Some(error.reason),
            _ => None,
        })
        .collect();
    assert_eq!(reasons, vec![UserReason::Refused]);
    assert_eq!(
        credential_events(&events, &key).len(),
        1,
        "the credentials stay"
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The credentials were kept, so the next start verifies again; error 2
    // turns them down, and they still stay.
    {
        let mut fake = server.fake();
        fake.requests.clear();
        fake.hap.answers.clear();
        fake.hap.back_off = None;
        fake.hap
            .answers
            .push((("/pair-verify", 1), Answer::Error(2)));
    }
    sender.add_speaker(device, with_password());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    assert!(
        server
            .fake()
            .keys()
            .contains(&"POST /pair-verify".to_owned())
    );
    assert_eq!(
        errors(&events, &key),
        vec![ErrorKind::PairingFailed, ErrorKind::PairingRequired]
    );
    assert_eq!(credential_events(&events, &key).len(), 1);
    sender.shutdown();
}

fn pairing_events(events: &Events, key: &DeviceKey) -> Vec<PairingEvent> {
    events
        .seen
        .iter()
        .filter_map(|(_, event)| match event {
            SenderEvent::Pairing { key: k, event } if k == key => Some(event.clone()),
            _ => None,
        })
        .collect()
}

/// Waits for the `nth` (from 1) pairing event of a device that `wanted`
/// accepts.
fn wait_pairing(
    events: &mut Events,
    sender: &Sender,
    key: &DeviceKey,
    nth: usize,
    wanted: impl Fn(&PairingEvent) -> bool,
) -> Option<PairingEvent> {
    let found = |events: &Events| {
        events
            .seen
            .iter()
            .filter_map(|(_, event)| match event {
                SenderEvent::Pairing { key: k, event } if k == key && wanted(event) => {
                    Some(event.clone())
                }
                _ => None,
            })
            .nth(nth - 1)
    };
    let deadline = std::time::Instant::now() + LONG;
    loop {
        events.drain(sender);
        if let Some(event) = found(events) {
            return Some(event);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// covers: P152
#[test]
fn a_forgotten_airplay2_pairing_pairs_again_and_never_verifies_with_the_old_credentials() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 51);
    let key = device.key.clone();

    sender.start_pairing(device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(&mut events, &sender, &key, 1, pin_requested).is_some());
    sender.submit_pin(&key, "4821").expect("digits");
    let paired = wait_pairing(&mut events, &sender, &key, 1, |event| {
        matches!(event, PairingEvent::HomeKitPaired(_))
    });
    let Some(PairingEvent::HomeKitPaired(credentials)) = paired else {
        panic!("{paired:?} {:?}", server.fake().keys());
    };
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device.clone(), paired_options);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&key)
    );

    // The user forgets the pairing, then turns the speaker on again.
    sender.forget_homekit(&key);
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );
    server.fake().requests.clear();
    sender.add_speaker(device.clone(), options());
    let refused = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(_) } if *k == key)
    });
    assert!(refused.is_some(), "{:?}", events.of(&key));
    assert_eq!(errors(&events, &key), [ErrorKind::PairingRequired]);
    let keys = server.fake().keys();
    assert!(!keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    sender.remove_speaker(&key);

    // A new PIN pairing runs pair-setup again.
    server.fake().requests.clear();
    sender.start_pairing(device);
    assert!(wait_pairing(&mut events, &sender, &key, 2, pin_requested).is_some());
    sender.submit_pin(&key, "4821").expect("digits");
    assert!(
        wait_pairing(&mut events, &sender, &key, 2, |event| {
            matches!(event, PairingEvent::HomeKitPaired(_))
        })
        .is_some()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    sender.shutdown();
}

// covers: P61, P149, P153, P170
#[test]
fn the_host_pairs_an_airplay2_speaker_with_a_pin() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x4c),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 50);
    let key = device.key.clone();

    // An every-time receiver (flags bit 3): a later connection's
    // pair-verify fails.
    server.fake().hap.pairing_per_connection = true;

    // A wrong PIN: the receiver asks for it again on the same connection.
    sender.start_pairing(device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(&mut events, &sender, &key, 1, pin_requested).is_some());
    sender.submit_pin(&key, "1111").expect("digits");
    assert!(
        wait_pairing(&mut events, &sender, &key, 2, pin_requested).is_some(),
        "{:?} {:?}",
        pairing_events(&events, &key),
        server.fake().keys()
    );
    assert!(
        !events.seen.iter().any(|(_, event)| matches!(
            event,
            SenderEvent::Pairing {
                event: PairingEvent::Failed { .. },
                ..
            }
        )),
        "{:?}",
        events.of(&key)
    );
    sender.submit_pin(&key, "4821").expect("digits");
    let paired = wait_pairing(&mut events, &sender, &key, 1, |event| {
        matches!(
            event,
            PairingEvent::PairedForSession | PairingEvent::HomeKitPaired(_)
        )
    });
    assert_eq!(
        paired,
        Some(PairingEvent::PairedForSession),
        "nothing to store: {:?}",
        server.fake().keys()
    );
    let keys = server.fake().keys();
    let starts = keys.iter().filter(|k| *k == "POST /pair-pin-start").count();
    assert_eq!(starts, 1, "{keys:?}");
    assert!(!keys.contains(&"SETUP session".to_owned()), "{keys:?}");

    // The host adds the speaker: its session goes on over the pairing
    // connection, with no pair-verify the receiver would refuse.
    server.fake().requests.clear();
    sender.add_speaker(device.clone(), options());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"SETUP session".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    assert_eq!(server.fake().connections, 1);
    sender.shutdown();

    // With the switch off the same request reaches nothing AirPlay 2.
    server.fake().requests.clear();
    let (sender, writer) = Sender::start(SenderConfig::default()).expect("the sender starts");
    let _host = HostAudio::start(writer);
    let mut events = Events::default();
    sender.start_pairing(device);
    let failed = wait_pairing(&mut events, &sender, &key, 1, |event| {
        matches!(event, PairingEvent::Failed { .. })
    });
    assert!(failed.is_some());
    assert!(
        server.fake().requests.is_empty(),
        "{:?}",
        server.fake().keys()
    );
    sender.shutdown();
}

// covers: P153
#[test]
fn a_pairing_connection_the_host_lets_go_closes_and_the_next_session_verifies() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 52);
    let key = device.key.clone();

    sender.start_pairing(device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(&mut events, &sender, &key, 1, pin_requested).is_some());
    sender.submit_pin(&key, "4821").expect("digits");
    let paired = wait_pairing(&mut events, &sender, &key, 1, |event| {
        matches!(event, PairingEvent::HomeKitPaired(_))
    });
    let Some(PairingEvent::HomeKitPaired(credentials)) = paired else {
        panic!("{paired:?} {:?}", server.fake().keys());
    };
    sender.cancel_pairing(&key);

    server.fake().requests.clear();
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device, paired_options);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    assert_eq!(server.fake().connections, 2);
    sender.shutdown();
}

/// Pairs with a receiver that asks for a code the first time only and
/// returns the credentials, with the pairing connection still held.
fn pair_and_hold(
    server: &Ap2Server,
    sender: &Sender,
    events: &mut Events,
    device: &Device,
) -> HomeKitCredentials {
    let key = device.key.clone();
    sender.start_pairing(device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(events, sender, &key, 1, pin_requested).is_some());
    sender.submit_pin(&key, "4821").expect("digits");
    let paired = wait_pairing(events, sender, &key, 1, |event| {
        matches!(event, PairingEvent::HomeKitPaired(_))
    });
    let Some(PairingEvent::HomeKitPaired(credentials)) = paired else {
        panic!("{paired:?} {:?}", server.fake().keys());
    };
    credentials
}

/// Starts the paired speaker and checks that its session opened a fresh
/// connection and verified the stored credentials on it, with no failed
/// attempt over the closed one first.
fn assert_next_session_verifies(
    server: &Ap2Server,
    sender: &Sender,
    events: &mut Events,
    device: Device,
    credentials: HomeKitCredentials,
) {
    let key = device.key.clone();
    server.fake().requests.clear();
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device, paired_options);
    assert!(
        events
            .wait_state(sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    assert_eq!(server.fake().connections, 2);
    assert!(errors(events, &key).is_empty(), "{:?}", events.of(&key));
}

fn ask_once_receiver() -> Ap2Server {
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    Ap2Server::start(fake)
}

// covers: P153
#[test]
fn a_pairing_connection_unclaimed_in_time_closes_and_the_next_session_verifies() {
    let _serial = serial();
    let server = ask_once_receiver();
    let (sender, _host) = start_with(SenderConfig {
        pairing_hold: Duration::from_millis(300),
        ..SenderConfig::default()
    });
    let mut events = Events::default();
    let device = airplay2_only(&server, 56);
    let credentials = pair_and_hold(&server, &sender, &mut events, &device);

    std::thread::sleep(Duration::from_secs(1));
    assert_next_session_verifies(&server, &sender, &mut events, device, credentials);
    sender.shutdown();
}

// covers: P153
#[test]
fn a_pairing_connection_the_receiver_closes_is_not_reused() {
    let _serial = serial();
    let server = ask_once_receiver();
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 57);
    let credentials = pair_and_hold(&server, &sender, &mut events, &device);

    server.cut();
    std::thread::sleep(Duration::from_millis(500));
    assert_next_session_verifies(&server, &sender, &mut events, device, credentials);
    sender.shutdown();
}

// covers: P153, P158
#[test]
fn a_pairing_connection_outside_the_ptp_family_is_not_claimed() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start_on(IpAddr::V6(Ipv6Addr::LOCALHOST), fake);
    let (sender, _host) = start_with(SenderConfig {
        ptp_ports: common::net::free_ptp_ports(),
        ptp_receiver_ports: common::net::free_ptp_ports(),
        ..SenderConfig::default()
    });
    let mut events = Events::default();
    // PTP-capable with IPv4 first, so the PTP service goes to IPv4, while
    // only IPv6 answers: the pairing connection is outside its family.
    let id = 58;
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, id]);
    let mut record = airplay_record(server.address.port(), id);
    record.txt[0] = b"features=0x0,0x10240".to_vec();
    record.addresses = vec![
        ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ScopedAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST)),
    ];
    let device =
        Device::from_records(DeviceKey::Id(device_id), None, Some(&record)).expect("device");
    let key = device.key.clone();
    let credentials = pair_and_hold(&server, &sender, &mut events, &device);
    let connections = server.fake().connections;

    server.fake().requests.clear();
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device, paired_options);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    let verify = keys.iter().position(|k| k == "POST /pair-verify");
    let setup = keys.iter().position(|k| k == "SETUP session");
    assert!(
        verify.is_some_and(|v| setup.is_some_and(|s| v < s)),
        "{keys:?}"
    );
    assert!(server.fake().connections > connections);
    sender.shutdown();
}

/// Pairs with a receiver that asks for a code the first time only and
/// returns the credentials, with the pairing connection let go.
fn pair_first_time(
    server: &Ap2Server,
    sender: &Sender,
    events: &mut Events,
    device: &Device,
) -> HomeKitCredentials {
    let key = device.key.clone();
    sender.start_pairing(device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(events, sender, &key, 1, pin_requested).is_some());
    sender.submit_pin(&key, "4821").expect("digits");
    let paired = wait_pairing(events, sender, &key, 1, |event| {
        matches!(event, PairingEvent::HomeKitPaired(_))
    });
    let Some(PairingEvent::HomeKitPaired(credentials)) = paired else {
        panic!(
            "{:?} {:?}",
            pairing_events(events, &key),
            server.fake().keys()
        );
    };
    sender.cancel_pairing(&key);
    credentials
}

// covers: P154
#[test]
fn a_refused_verify_ends_the_attempt_once() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 53);
    let key = device.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &device);

    // The receiver turns M2 down every time it is asked.
    server
        .fake()
        .hap
        .answers
        .push((("/pair-verify", 1), Answer::Error(2)));
    let connections = server.fake().connections;
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device, paired_options);
    let refused = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(_) } if *k == key)
    });
    assert!(refused.is_some(), "{:?}", events.of(&key));
    std::thread::sleep(QUIET);
    events.drain(&sender);
    assert_eq!(errors(&events, &key), [ErrorKind::PairingRequired]);
    assert!(credential_events(&events, &key).is_empty());
    assert_eq!(
        server.fake().connections,
        connections + 1,
        "no second connection"
    );
    sender.shutdown();
}

// covers: P61, P154, P182
#[test]
fn stored_credentials_stay_and_verify_once_after_a_receiver_asks_every_time() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 54);
    let key = device.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &device);

    // The user sets the TV to ask for a code every time: it refuses the
    // one pair-verify the sender tries first.
    {
        let mut fake = server.fake();
        fake.info_body = status_flags_body(0x4c);
        fake.hap.pairing_per_connection = true;
        fake.requests.clear();
    }
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(device, paired_options);
    let refused = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(_) } if *k == key)
    });
    assert!(refused.is_some(), "{:?}", events.of(&key));
    std::thread::sleep(QUIET);
    events.drain(&sender);
    assert_eq!(errors(&events, &key), [ErrorKind::PairingRequired]);
    assert!(credential_events(&events, &key).is_empty());
    assert!(retrying(&events, &key).is_empty(), "{:?}", events.of(&key));
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    assert!(
        !keys.contains(&"POST /pair-pin-start".to_owned()),
        "{keys:?}"
    );
    sender.shutdown();
}

/// The Retrying states the speaker reported.
fn retrying(events: &Events, key: &DeviceKey) -> Vec<SpeakerEvent> {
    events
        .of(key)
        .into_iter()
        .filter(|event| matches!(event, SpeakerEvent::State(SpeakerState::Retrying { .. })))
        .collect()
}

/// Whether a speaker event reports on the session, not on its credentials.
fn session_status(event: &SpeakerEvent) -> bool {
    matches!(
        event,
        SpeakerEvent::State(_)
            | SpeakerEvent::Path(_)
            | SpeakerEvent::Error(_)
            | SpeakerEvent::Warning(_)
            | SpeakerEvent::Latency(_)
            | SpeakerEvent::Methods(_)
            | SpeakerEvent::Server(_)
            | SpeakerEvent::AudioJack(_)
            | SpeakerEvent::VolumeReported(_)
            | SpeakerEvent::PtpOpened
            | SpeakerEvent::TimingRemembered(_)
            | SpeakerEvent::TimingForgotten
            | SpeakerEvent::Trace(_)
    )
}

/// The events of a speaker about its credentials, none about its session.
fn credential_events(events: &Events, key: &DeviceKey) -> Vec<SpeakerEvent> {
    events
        .of(key)
        .into_iter()
        .filter(|event| !session_status(event))
        .collect()
}

/// What a host at a paired speaker's address may answer without the
/// receiver's keys: each one only marks the speaker as needing a pairing.
#[derive(Debug, Clone, Copy)]
enum Impostor {
    RefusesVerify(u16),
    SignsWithItsOwnKey,
    AsksCodeWithItsOwnKey,
}

// An unauthenticated rejection keeps the stored credentials: once the
// impostor is gone, the next start verifies with them again.
// covers: P61, P154
#[test]
fn an_unauthenticated_rejection_keeps_the_stored_credentials() {
    let _serial = serial();
    for (id, impostor) in [
        (58, Impostor::RefusesVerify(403)),
        (61, Impostor::RefusesVerify(470)),
        (59, Impostor::SignsWithItsOwnKey),
        (60, Impostor::AsksCodeWithItsOwnKey),
    ] {
        let mut fake = FakeAp2::new();
        fake.hap.code = "4821".to_owned();
        fake.info_body = common::ap2::plist(common::ap2::dict(&[(
            "statusFlags",
            common::ap2::int(0x244),
        )]));
        let server = Ap2Server::start(fake);
        let (sender, _host) = start();
        let mut events = Events::default();
        let device = airplay2_only(&server, id);
        let key = device.key.clone();
        let credentials = pair_first_time(&server, &sender, &mut events, &device);
        let mut paired_options = options();
        paired_options.homekit_credentials = Some(credentials);

        {
            let mut fake = server.fake();
            match impostor {
                Impostor::RefusesVerify(status) => fake
                    .hap
                    .answers
                    .push((("/pair-verify", 1), Answer::Status(status))),
                Impostor::SignsWithItsOwnKey => fake.hap.seed = [0x77; 32],
                Impostor::AsksCodeWithItsOwnKey => {
                    fake.info_body = status_flags_body(0x8);
                    fake.hap.seed = [0x77; 32];
                }
            }
        }
        sender.add_speaker(device.clone(), paired_options.clone());
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
                .is_some(),
            "{impostor:?} {:?}",
            events.of(&key)
        );
        let reasons: Vec<(ErrorKind, UserReason)> = events
            .of(&key)
            .into_iter()
            .filter_map(|event| match event {
                SpeakerEvent::Error(error) => Some((error.error.kind, error.reason)),
                _ => None,
            })
            .collect();
        assert_eq!(
            reasons,
            [(ErrorKind::PairingRequired, UserReason::PairingRequired)],
            "{impostor:?}"
        );
        let about_credentials = credential_events(&events, &key);
        assert!(
            about_credentials.is_empty(),
            "{impostor:?}: nothing tells the host to delete its copy: {about_credentials:?}"
        );
        sender.remove_speaker(&key);
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
                .is_some()
        );

        // The impostor is gone: the same credentials verify again.
        {
            let mut fake = server.fake();
            fake.hap.answers.clear();
            fake.hap.seed = [0x42; 32];
            fake.info_body = common::ap2::plist(common::ap2::dict(&[(
                "statusFlags",
                common::ap2::int(0x244),
            )]));
            fake.requests.clear();
        }
        sender.add_speaker(device, paired_options);
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
                .is_some(),
            "{impostor:?} {:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        let keys = server.fake().keys();
        assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
        assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
        sender.shutdown();
    }
}

// A session whose pair-verify with the turned-down credentials plays proves
// the receiver holds them, so they count as kept again: a password the
// receiver asks for later no longer takes their place.
// covers: P61, P154
#[test]
fn turned_down_credentials_a_session_verifies_and_plays_on_are_kept_again() {
    let _serial = serial();
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(0x244),
    )]));
    let server = Ap2Server::start(fake);
    let (sender, _host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, 62);
    let key = device.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &device);
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    paired_options.password = Some(Secret::new("4821".to_owned()));

    server
        .fake()
        .hap
        .answers
        .push((("/pair-verify", 1), Answer::Status(470)));
    sender.add_speaker(device.clone(), paired_options.clone());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    server.fake().hap.answers.clear();
    sender.add_speaker(device.clone(), paired_options.clone());
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The receiver now asks for a password: proven credentials verify.
    {
        let mut fake = server.fake();
        fake.info_body = common::ap2::plist(common::ap2::dict(&[(
            "statusFlags",
            common::ap2::int(0x2C4),
        )]));
        fake.requests.clear();
    }
    sender.add_speaker(device, paired_options);
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?} {:?}",
        events.of(&key),
        server.fake().keys()
    );
    let keys = server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(!keys.contains(&"POST /pair-setup".to_owned()), "{keys:?}");
    sender.shutdown();
}

/// The paired speaker's own `_airplay._tcp` record next to a `_raop._tcp`
/// record that names its device id but points at another host, as any host
/// on the LAN can publish one.
fn with_forged_raop(server: &Ap2Server, forger: &NetReceiver, id: u8) -> Device {
    let device_id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, id]);
    let raop = forger.record(id, PCM_TXT);
    let airplay = airplay_record(server.address.port(), id);
    Device::from_records(DeviceKey::Id(device_id), Some(&raop), Some(&airplay)).expect("device")
}

fn assert_untouched(forger: &NetReceiver) {
    let log = forger.log();
    assert!(log.connections.is_empty(), "{:?}", log.keys());
    assert!(log.requests.is_empty(), "{:?}", log.keys());
}

// covers: P2
#[test]
fn a_forged_raop_record_never_moves_a_homekit_paired_speaker_to_airplay1() {
    let _serial = serial();
    let server = ask_once_receiver();
    let forger = NetReceiver::start(Behavior::default());
    let (sender, _host) = start();
    let mut events = Events::default();
    let id = 59;
    let paired = airplay2_only(&server, id);
    let key = paired.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &paired);
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    let forged = with_forged_raop(&server, &forger, id);

    for round in 1..=2 {
        server.fake().requests.clear();
        sender.add_speaker(forged.clone(), paired_options.clone());
        assert!(
            events
                .wait_state(&sender, &key, round, LONG, |s| *s == SpeakerState::Playing)
                .is_some(),
            "{:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        let keys = server.fake().keys();
        assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
        assert_untouched(&forger);
        // Switching the speaker off and on starts the path choice over.
        sender.remove_speaker(&key);
        assert!(
            events
                .wait_state(&sender, &key, round, LONG, |s| *s == SpeakerState::Stopped)
                .is_some()
        );
    }

    // Without its `_airplay._tcp` record the speaker can't be reached on
    // the path it is paired on, and it is not played over AirPlay 1.
    sender.add_speaker(forger.device(id, PCM_TXT), paired_options);
    let refused = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(_) } if *k == key)
    });
    assert!(refused.is_some(), "{:?}", events.of(&key));
    assert_eq!(errors(&events, &key), [ErrorKind::Unreachable]);
    std::thread::sleep(Duration::from_millis(300));
    assert_untouched(&forger);
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 3, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // Forgetting the pairing lifts the pin: an unpaired speaker takes
    // AirPlay 1 as before.
    sender.forget_homekit(&key);
    sender.add_speaker(forged, options());
    assert!(
        wait_until(LONG, || !forger.log().requests.is_empty()),
        "{:?}",
        events.of(&key)
    );
    sender.shutdown();
}

// covers: P2
#[test]
fn a_homekit_paired_speaker_with_the_airplay2_switch_off_is_not_played_over_airplay1() {
    let _serial = serial();
    let server = ask_once_receiver();
    let forger = NetReceiver::start(Behavior::default());
    let id = 60;
    let credentials = {
        let (sender, _host) = start();
        let mut events = Events::default();
        let paired = airplay2_only(&server, id);
        let credentials = pair_first_time(&server, &sender, &mut events, &paired);
        sender.shutdown();
        credentials
    };
    let (sender, writer) = Sender::start(SenderConfig {
        airplay2: false,
        airplay2_device_id: Some([0x10, 0x20, 0x30, 0x40, 0x50, 0x60]),
        ..SenderConfig::default()
    })
    .expect("the sender starts");
    let _host = HostAudio::start(writer);
    let mut events = Events::default();
    let forged = with_forged_raop(&server, &forger, id);
    let key = forged.key.clone();
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    sender.add_speaker(forged, paired_options);
    let refused = events.wait_for(&sender, LONG, |event| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::Error(_) } if *k == key)
    });
    assert!(refused.is_some(), "{:?}", events.of(&key));
    assert_eq!(
        errors(&events, &key),
        [ErrorKind::Unsupported(UnsupportedReason::AirPlay2Only)]
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_untouched(&forger);
    sender.shutdown();
}

// A host that publishes both records of a paired speaker and turns its
// pair-verify down with 470 never lifts the pin: a later start and a PIN
// pairing for the speaker go nowhere near its RAOP address.
// covers: P2, P154
#[test]
fn a_forger_refusing_the_verify_never_moves_a_paired_speaker_to_airplay1() {
    let _serial = serial();
    let server = ask_once_receiver();
    let forger_ap2 = ask_once_receiver();
    forger_ap2
        .fake()
        .hap
        .answers
        .push((("/pair-verify", 1), Answer::Status(470)));
    let forger = NetReceiver::start(Behavior::default());
    let (sender, _host) = start();
    let mut events = Events::default();
    let id = 62;
    let paired = airplay2_only(&server, id);
    let key = paired.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &paired);
    let mut paired_options = options();
    paired_options.homekit_credentials = Some(credentials);
    let forged = with_forged_raop(&forger_ap2, &forger, id);

    sender.add_speaker(forged.clone(), paired_options);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    assert_eq!(errors(&events, &key), [ErrorKind::PairingRequired]);
    let about_credentials = credential_events(&events, &key);
    assert!(
        about_credentials.is_empty(),
        "nothing tells the host to delete its copy: {about_credentials:?}"
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );
    assert_untouched(&forger);

    // Selected again, with only the sender's own copy of the credentials.
    sender.add_speaker(forged.clone(), options());
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Failed)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    assert_untouched(&forger);
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );

    // The PIN pairing the host then offers goes over AirPlay 2 as well.
    let ended =
        |event: &PairingEvent| matches!(event, PairingEvent::Failed { .. } | PairingEvent::Stopped);
    events.drain(&sender);
    let ended_before = events
        .seen
        .iter()
        .filter(|(_, event)| {
            matches!(event, SenderEvent::Pairing { key: k, event } if *k == key && ended(event))
        })
        .count();
    forger_ap2.fake().requests.clear();
    sender.start_pairing(forged);
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(&mut events, &sender, &key, 2, pin_requested).is_some());
    sender.cancel_pairing(&key);
    assert!(
        wait_pairing(&mut events, &sender, &key, ended_before + 1, ended).is_some(),
        "{:?}",
        events.seen
    );
    let keys = forger_ap2.fake().keys();
    assert!(
        keys.contains(&"POST /pair-pin-start".to_owned()),
        "{keys:?}"
    );
    assert_untouched(&forger);
    sender.shutdown();
}

// After a restart the host's stored credentials reach the sender only in a
// target member's options: the target still plays over AirPlay 2, and no
// member goes to a RAOP address.
// covers: P2, P177
#[test]
fn a_target_with_a_paired_member_plays_over_airplay2_from_its_first_start() {
    let _serial = serial();
    let paired_server = ask_once_receiver();
    let forger = NetReceiver::start(Behavior::default());
    let partner_raop = NetReceiver::start(Behavior::default());
    let partner_server = Ap2Server::start(FakeAp2::new());
    let (a, b) = (63, 64);
    let credentials = {
        let (sender, _host) = start();
        let mut events = Events::default();
        let device = airplay2_only(&paired_server, a);
        let credentials = pair_first_time(&paired_server, &sender, &mut events, &device);
        sender.shutdown();
        credentials
    };
    let paired = with_forged_raop(&paired_server, &forger, a);
    let partner = Device::from_records(
        DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, b])),
        Some(&partner_raop.record(b, PCM_TXT)),
        Some(&airplay_record(partner_server.address.port(), b)),
    )
    .expect("device");
    let member = |device: &Device, n: u8| Member {
        key: device.key.clone(),
        name: format!("Member {n}"),
        device: Some(Box::new(device.clone())),
    };
    let target = Target {
        id: TargetId {
            kind: TargetKind::StereoPair,
            key: "a1b2c3d4".to_owned(),
        },
        name: "Kitchen".to_owned(),
        members: vec![member(&paired, a), member(&partner, b)],
        leader: Some(paired.key.clone()),
        control: None,
        expected_members: Some(2),
        partner_unreachable: false,
    };

    // Each member takes an AirPlay 2 place (P169), so the default limit.
    let (sender, _host) = start_with(SenderConfig::default());
    let mut events = Events::default();
    let paired_key = paired.key.clone();
    sender.add_target(target, options(), |key, own| {
        if *key == paired_key {
            own.homekit_credentials = Some(credentials.clone());
        }
    });
    for key in [&paired.key, &partner.key] {
        assert!(
            events
                .wait_state(&sender, key, 1, LONG, |s| *s == SpeakerState::Playing)
                .is_some(),
            "{:?}",
            events.of(key)
        );
    }
    let keys = paired_server.fake().keys();
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
    assert!(wait_until(LONG, || partner_server
        .fake()
        .keys()
        .contains(&"RECORD".to_owned())));
    assert_untouched(&forger);
    assert_untouched(&partner_raop);
    sender.shutdown();
}

// An impostor can answer /info with any statusFlags without the receiver's
// keys, so none may cost the stored credentials: a receiver that holds them
// verifies and plays under every combination, bit 3 included.
// covers: P61, P154, P182
#[test]
fn no_status_flags_in_an_info_answer_make_the_sender_drop_stored_credentials() {
    let _serial = serial();
    let genuine = 0x244;
    let cases: [(u8, i64); 10] = [
        (63, 0x8),
        (64, 0x4c),
        (65, 0x8 | 0x80),
        (66, 0x8 | 0x200),
        (67, 0x8 | 0x80 | 0x200),
        (68, 0x0),
        (69, 0x4),
        (70, 0x80),
        (71, 0x200),
        (72, 0x80 | 0x200),
    ];
    for (id, flags) in cases {
        let mut fake = FakeAp2::new();
        fake.hap.code = "4821".to_owned();
        fake.info_body = common::ap2::plist(common::ap2::dict(&[(
            "statusFlags",
            common::ap2::int(genuine),
        )]));
        let server = Ap2Server::start(fake);
        let (sender, _host) = start();
        let mut events = Events::default();
        let device = airplay2_only(&server, id);
        let key = device.key.clone();
        let credentials = pair_first_time(&server, &sender, &mut events, &device);
        let mut paired_options = options();
        paired_options.homekit_credentials = Some(credentials);
        {
            let mut fake = server.fake();
            fake.info_body = common::ap2::plist(common::ap2::dict(&[(
                "statusFlags",
                common::ap2::int(flags),
            )]));
            fake.requests.clear();
        }

        sender.add_speaker(device.clone(), paired_options.clone());
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
                .is_some(),
            "{flags:#x}: {:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        sender.remove_speaker(&key);
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
                .is_some(),
            "{flags:#x}"
        );
        let keys = server.fake().keys();
        assert!(
            keys.contains(&"POST /pair-verify".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert!(
            !keys.contains(&"POST /pair-setup".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert_eq!(errors(&events, &key), [], "{flags:#x}");
        let about_credentials = credential_events(&events, &key);
        assert!(
            about_credentials.is_empty(),
            "{flags:#x}: nothing tells the host to delete its copy: {about_credentials:?}"
        );

        // The genuine answer is back: the same credentials verify, no PIN.
        {
            let mut fake = server.fake();
            fake.info_body = common::ap2::plist(common::ap2::dict(&[(
                "statusFlags",
                common::ap2::int(genuine),
            )]));
            fake.requests.clear();
        }
        sender.add_speaker(device, paired_options);
        assert!(
            events
                .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Playing)
                .is_some(),
            "{flags:#x}: {:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        let keys = server.fake().keys();
        assert!(
            keys.contains(&"POST /pair-verify".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert!(
            !keys.contains(&"POST /pair-setup".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        sender.shutdown();
    }
}

fn status_flags_body(flags: i64) -> Vec<u8> {
    common::ap2::plist(common::ap2::dict(&[(
        "statusFlags",
        common::ap2::int(flags),
    )]))
}

// Anyone can answer /info with bit 3, so it alone costs neither a PIN prompt
// nor a turn-down: a receiver that still holds the stored credentials plays.
// covers: P61, P154, P182
#[test]
fn a_pin_flag_alone_verifies_with_the_stored_credentials_and_plays() {
    let _serial = serial();
    for (id, flags) in [(73u8, 0x8), (74, 0x4c), (75, 0x8 | 0x80)] {
        let mut fake = FakeAp2::new();
        fake.hap.code = "4821".to_owned();
        fake.info_body = status_flags_body(0x244);
        let server = Ap2Server::start(fake);
        let (sender, _host) = start();
        let mut events = Events::default();
        let device = airplay2_only(&server, id);
        let key = device.key.clone();
        let credentials = pair_first_time(&server, &sender, &mut events, &device);
        let mut paired_options = options();
        paired_options.homekit_credentials = Some(credentials);
        // Turned-down credentials would give way to this password (P61).
        paired_options.password = Some(Secret::new("4821".to_owned()));
        {
            let mut fake = server.fake();
            fake.info_body = status_flags_body(flags);
            fake.requests.clear();
        }

        // A turn-down after the first session would end the second one in
        // a PIN or password pairing.
        for session in 1..=2 {
            sender.add_speaker(device.clone(), paired_options.clone());
            assert!(
                events
                    .wait_state(&sender, &key, session, LONG, |s| *s
                        == SpeakerState::Playing)
                    .is_some(),
                "{flags:#x} session {session}: {:?} {:?}",
                events.of(&key),
                server.fake().keys()
            );
            sender.remove_speaker(&key);
            assert!(
                events
                    .wait_state(&sender, &key, session, LONG, |s| *s
                        == SpeakerState::Stopped)
                    .is_some(),
                "{flags:#x} session {session}"
            );
        }
        let keys = server.fake().keys();
        assert!(
            keys.contains(&"POST /pair-verify".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert!(
            !keys.contains(&"POST /pair-setup".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert!(
            !keys.contains(&"POST /pair-pin-start".to_owned()),
            "{flags:#x}: {keys:?}"
        );
        assert_eq!(errors(&events, &key), [], "{flags:#x}");
        assert!(credential_events(&events, &key).is_empty(), "{flags:#x}");
        sender.shutdown();
    }
}

// Bit 3 and a failed pair-verify: a TV now set to ask every time, or an
// impostor without the receiver's key. Only that failure turns the stored
// credentials down and offers the PIN; the next session asks for it without
// verifying again, and the host's copy stays.
// covers: P61, P154, P182
#[test]
fn a_pin_flag_and_a_failed_verify_turn_the_credentials_down_and_offer_the_pin() {
    let _serial = serial();
    for (id, impostor) in [(76u8, false), (77, true)] {
        let mut fake = FakeAp2::new();
        fake.hap.code = "4821".to_owned();
        fake.info_body = status_flags_body(0x244);
        let server = Ap2Server::start(fake);
        let (sender, _host) = start();
        let mut events = Events::default();
        let device = airplay2_only(&server, id);
        let key = device.key.clone();
        let credentials = pair_first_time(&server, &sender, &mut events, &device);
        let mut paired_options = options();
        paired_options.homekit_credentials = Some(credentials);
        {
            let mut fake = server.fake();
            fake.info_body = status_flags_body(0x4c);
            if impostor {
                fake.hap.seed = [0x77; 32];
            } else {
                fake.hap.pairing_per_connection = true;
            }
            fake.requests.clear();
        }

        sender.add_speaker(device.clone(), paired_options.clone());
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Failed)
                .is_some(),
            "impostor {impostor}: {:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        let reasons: Vec<(ErrorKind, UserReason)> = events
            .of(&key)
            .into_iter()
            .filter_map(|event| match event {
                SpeakerEvent::Error(error) => Some((error.error.kind, error.reason)),
                _ => None,
            })
            .collect();
        assert_eq!(
            reasons,
            [(ErrorKind::PairingRequired, UserReason::PairingRequired)],
            "impostor {impostor}"
        );
        let keys = server.fake().keys();
        assert!(
            keys.contains(&"POST /pair-verify".to_owned()),
            "impostor {impostor}: one pair-verify first: {keys:?}"
        );
        assert!(
            !keys.contains(&"POST /pair-setup".to_owned()),
            "impostor {impostor}: {keys:?}"
        );
        sender.remove_speaker(&key);
        assert!(
            events
                .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
                .is_some()
        );

        // Turned down: the next session asks for the PIN at once.
        server.fake().requests.clear();
        sender.add_speaker(device.clone(), paired_options.clone());
        assert!(
            events
                .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Failed)
                .is_some(),
            "impostor {impostor}: {:?} {:?}",
            events.of(&key),
            server.fake().keys()
        );
        assert_eq!(
            errors(&events, &key),
            [ErrorKind::PairingRequired, ErrorKind::PairingRequired],
            "impostor {impostor}"
        );
        let keys = server.fake().keys();
        assert!(
            !keys.contains(&"POST /pair-verify".to_owned()),
            "impostor {impostor}: {keys:?}"
        );
        assert!(
            credential_events(&events, &key).is_empty(),
            "impostor {impostor}: nothing tells the host to delete its copy"
        );
        sender.remove_speaker(&key);
        assert!(
            events
                .wait_state(&sender, &key, 2, LONG, |s| *s == SpeakerState::Stopped)
                .is_some()
        );

        // The PIN the host is offered.
        sender.start_pairing(device);
        let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
        assert!(
            wait_pairing(&mut events, &sender, &key, 2, pin_requested).is_some(),
            "impostor {impostor}: {:?}",
            pairing_events(&events, &key)
        );
        sender.cancel_pairing(&key);
        sender.shutdown();
    }
}

/// A speaker paired with a PIN whose `/info` now sets bit 3, with nothing
/// turned down yet. The fake keeps the pairing, so a verify answered as
/// usual plays.
struct PinFlagged {
    server: Ap2Server,
    sender: Sender,
    _host: HostAudio,
    events: Events,
    device: Device,
    key: DeviceKey,
    options: SpeakerOptions,
}

fn paired_then_pin_flagged(id: u8) -> PinFlagged {
    let mut fake = FakeAp2::new();
    fake.hap.code = "4821".to_owned();
    fake.info_body = status_flags_body(0x244);
    let server = Ap2Server::start(fake);
    let (sender, host) = start();
    let mut events = Events::default();
    let device = airplay2_only(&server, id);
    let key = device.key.clone();
    let credentials = pair_first_time(&server, &sender, &mut events, &device);
    let mut options = options();
    options.homekit_credentials = Some(credentials);
    {
        let mut fake = server.fake();
        fake.info_body = status_flags_body(0x4c);
        fake.requests.clear();
    }
    PinFlagged {
        server,
        sender,
        _host: host,
        events,
        device,
        key,
        options,
    }
}

fn count_states(events: &Events, key: &DeviceKey, state: &SpeakerState) -> usize {
    events
        .of(key)
        .iter()
        .filter(|event| matches!(event, SpeakerEvent::State(s) if s == state))
        .count()
}

impl PinFlagged {
    /// Starts `device` and returns how many errors the speaker had before.
    fn start(&mut self, device: Device) -> usize {
        self.events.drain(&self.sender);
        let before = errors(&self.events, &self.key).len();
        self.server.fake().requests.clear();
        self.sender.add_speaker(device, self.options.clone());
        before
    }

    /// Stops the speaker at its first error after `before`, returning the
    /// new error kinds and the requests the fake read.
    fn stop_at_error(&mut self, before: usize, case: &str) -> (Vec<ErrorKind>, Vec<String>) {
        let stopped = count_states(&self.events, &self.key, &SpeakerState::Stopped);
        let (events, sender, key) = (&mut self.events, &self.sender, &self.key);
        let failed = wait_until(LONG, || {
            events.drain(sender);
            errors(events, key).len() > before
        });
        assert!(failed, "{case}: {:?}", self.events.of(&self.key));
        let seen = errors(&self.events, &self.key)[before..].to_vec();
        let keys = self.server.fake().keys();
        self.sender.remove_speaker(&self.key);
        assert!(
            self.events
                .wait_state(&self.sender, &self.key, stopped + 1, LONG, |s| *s
                    == SpeakerState::Stopped)
                .is_some(),
            "{case}"
        );
        (seen, keys)
    }

    fn first_error(&mut self, device: Device, case: &str) -> (Vec<ErrorKind>, Vec<String>) {
        let before = self.start(device);
        self.stop_at_error(before, case)
    }

    /// The next start, with the receiver answering as usual, verifies with
    /// the stored credentials and plays: nothing marked them turned down.
    fn verifies_and_plays(&mut self, case: &str) {
        {
            let mut fake = self.server.fake();
            fake.hap.answers.clear();
            fake.hap.back_off = None;
            fake.silent.clear();
        }
        let playing = count_states(&self.events, &self.key, &SpeakerState::Playing);
        self.start(self.device.clone());
        assert!(
            self.events
                .wait_state(&self.sender, &self.key, playing + 1, LONG, |s| *s
                    == SpeakerState::Playing)
                .is_some(),
            "{case}: {:?} {:?}",
            self.events.of(&self.key),
            self.server.fake().keys()
        );
        let keys = self.server.fake().keys();
        assert!(
            keys.contains(&"POST /pair-verify".to_owned()),
            "{case}: {keys:?}"
        );
        assert_no_pin(&keys, case);
        assert!(
            credential_events(&self.events, &self.key).is_empty(),
            "{case}"
        );
    }
}

fn assert_no_pin(keys: &[String], case: &str) {
    assert!(
        !keys.contains(&"POST /pair-pin-start".to_owned()),
        "{case}: {keys:?}"
    );
    assert!(
        !keys.contains(&"POST /pair-setup".to_owned()),
        "{case}: {keys:?}"
    );
}

fn with_txt_flags(device: &Device, server: &Ap2Server, id: u8, flags: &str) -> Device {
    let mut record = airplay_record(server.address.port(), id);
    for entry in &mut record.txt {
        if entry.starts_with(b"flags=") {
            *entry = format!("flags={flags}").into_bytes();
        }
    }
    Device::from_records(device.key.clone(), None, Some(&record)).expect("device")
}

// Bit 3 in the TXT `flags`, with no `statusFlags` in `/info`, is the same
// unauthenticated hint: one verify first, and a PIN only after it fails.
// covers: P61, P153, P154
#[test]
fn a_pin_flag_from_txt_alone_verifies_first_and_only_a_failed_verify_offers_the_pin() {
    let _serial = serial();
    for (id, holds_pairing) in [(78u8, true), (79, false)] {
        let case = format!("holds pairing {holds_pairing}");
        let mut speaker = paired_then_pin_flagged(id);
        {
            let mut fake = speaker.server.fake();
            fake.info_body = common::ap2::plist(common::ap2::dict(&[]));
            fake.hap.pairing_per_connection = !holds_pairing;
        }
        let flagged = with_txt_flags(&speaker.device, &speaker.server, id, "0x4c");
        speaker.device = flagged.clone();
        if holds_pairing {
            for _ in 1..=2 {
                speaker.verifies_and_plays(&case);
                speaker.sender.remove_speaker(&speaker.key);
                let stopped = count_states(&speaker.events, &speaker.key, &SpeakerState::Stopped);
                assert!(
                    speaker
                        .events
                        .wait_state(&speaker.sender, &speaker.key, stopped + 1, LONG, |s| *s
                            == SpeakerState::Stopped)
                        .is_some()
                );
            }
            assert_eq!(errors(&speaker.events, &speaker.key), [], "{case}");
        } else {
            let (seen, keys) = speaker.first_error(flagged.clone(), &case);
            assert_eq!(seen, [ErrorKind::PairingRequired], "{case}");
            assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
            assert_no_pin(&keys, &case);
            let (seen, keys) = speaker.first_error(flagged, &case);
            assert_eq!(seen, [ErrorKind::PairingRequired], "{case}");
            assert!(
                !keys.contains(&"POST /pair-verify".to_owned()),
                "{case}: turned down, straight to the PIN: {keys:?}"
            );
            assert!(
                credential_events(&speaker.events, &speaker.key).is_empty(),
                "{case}"
            );
            speaker.sender.start_pairing(speaker.device.clone());
            let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
            assert!(
                wait_pairing(
                    &mut speaker.events,
                    &speaker.sender,
                    &speaker.key,
                    2,
                    pin_requested
                )
                .is_some(),
                "{case}: {:?}",
                pairing_events(&speaker.events, &speaker.key)
            );
            speaker.sender.cancel_pairing(&speaker.key);
        }
        speaker.sender.shutdown();
    }
}

// A 5xx to the verify under bit 3 is a passing fault on the receiver's side:
// Refused, the credentials stay unmarked, and no PIN is asked for.
// covers: P58, P154
#[test]
fn a_pin_flag_and_a_verify_answered_5xx_is_refused_and_keeps_the_credentials() {
    let _serial = serial();
    for (id, status) in [(80u8, 500u16), (81, 503)] {
        let case = format!("status {status}");
        let mut speaker = paired_then_pin_flagged(id);
        speaker
            .server
            .fake()
            .hap
            .answers
            .push((("/pair-verify", 1), Answer::Status(status)));
        let (seen, keys) = speaker.first_error(speaker.device.clone(), &case);
        assert_eq!(seen.first(), Some(&ErrorKind::Refused), "{case}: {seen:?}");
        assert!(
            !seen.contains(&ErrorKind::PairingRequired),
            "{case}: {seen:?}"
        );
        assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");
        assert_no_pin(&keys, &case);
        speaker.verifies_and_plays(&case);
        speaker.sender.shutdown();
    }
}

// Errors 1 and 3 to 7 describe the receiver's state, not the credentials.
// covers: P150, P154
#[test]
fn a_pin_flag_and_a_verify_error_other_than_2_fails_and_keeps_the_credentials() {
    let _serial = serial();
    for (id, code, kind) in [
        (82u8, 3u8, ErrorKind::PairingFailed),
        (83, 4, ErrorKind::PairingFailed),
        (84, 5, ErrorKind::PairingFailed),
        (85, 6, ErrorKind::PairingFailed),
        (88, 1, ErrorKind::PairingFailed),
        (89, 7, ErrorKind::Busy),
    ] {
        let case = format!("error {code}");
        let mut speaker = paired_then_pin_flagged(id);
        speaker
            .server
            .fake()
            .hap
            .answers
            .push((("/pair-verify", 1), Answer::Error(code)));
        let (seen, keys) = speaker.first_error(speaker.device.clone(), &case);
        assert_eq!(seen.first(), Some(&kind), "{case}: {seen:?}");
        assert!(
            !seen.contains(&ErrorKind::PairingRequired),
            "{case}: {seen:?}"
        );
        assert_no_pin(&keys, &case);
        speaker.verifies_and_plays(&case);
        speaker.sender.shutdown();
    }
}

// A connection lost during the verify says nothing about the credentials.
// covers: P141, P154
#[test]
fn a_pin_flag_and_a_connection_lost_during_the_verify_asks_for_no_pin() {
    let _serial = serial();
    let case = "lost";
    let mut speaker = paired_then_pin_flagged(86);
    speaker
        .server
        .fake()
        .silent
        .push("POST /pair-verify".to_owned());
    let before = speaker.start(speaker.device.clone());
    let asked = wait_until(LONG, || {
        speaker
            .server
            .fake()
            .keys()
            .contains(&"POST /pair-verify".to_owned())
    });
    assert!(asked, "{:?}", speaker.server.fake().keys());
    speaker.server.cut();
    let (seen, keys) = speaker.stop_at_error(before, case);
    assert!(
        matches!(seen.first(), Some(ErrorKind::Lost | ErrorKind::Unreachable)),
        "{seen:?}"
    );
    assert!(!seen.contains(&ErrorKind::PairingRequired), "{seen:?}");
    assert_no_pin(&keys, case);
    speaker.verifies_and_plays(case);
    speaker.sender.shutdown();
}

// Credentials a verify already turned down without bit 3: bit 3 then leads
// straight to the PIN, with no verify first.
// covers: P61, P154
#[test]
fn a_pin_flag_after_a_turn_down_goes_straight_to_the_pin() {
    let _serial = serial();
    let case = "turned down";
    let mut speaker = paired_then_pin_flagged(87);
    {
        let mut fake = speaker.server.fake();
        fake.info_body = status_flags_body(0x244);
        fake.hap
            .answers
            .push((("/pair-verify", 1), Answer::Error(2)));
    }
    let (seen, keys) = speaker.first_error(speaker.device.clone(), case);
    assert_eq!(seen, [ErrorKind::PairingRequired]);
    assert!(keys.contains(&"POST /pair-verify".to_owned()), "{keys:?}");

    {
        let mut fake = speaker.server.fake();
        fake.info_body = status_flags_body(0x4c);
        fake.hap.answers.clear();
    }
    let (seen, keys) = speaker.first_error(speaker.device.clone(), case);
    assert_eq!(seen, [ErrorKind::PairingRequired]);
    assert!(
        !keys.contains(&"POST /pair-verify".to_owned()),
        "no verify: {keys:?}"
    );
    assert_no_pin(&keys, case);
    assert!(credential_events(&speaker.events, &speaker.key).is_empty());

    speaker.sender.start_pairing(speaker.device.clone());
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(
        wait_pairing(
            &mut speaker.events,
            &speaker.sender,
            &speaker.key,
            2,
            pin_requested
        )
        .is_some(),
        "{:?}",
        pairing_events(&speaker.events, &speaker.key)
    );
    speaker.sender.cancel_pairing(&speaker.key);
    speaker.sender.shutdown();
}

// Credentials a PIN pairing got at M6 replace turned-down ones even when
// its verify failed: the next start verifies with them, PIN flag or not.
// covers: P153, P154
#[test]
fn credentials_from_a_pairing_whose_verify_failed_are_not_turned_down() {
    let _serial = serial();
    let case = "unverified";
    let mut speaker = paired_then_pin_flagged(88);
    {
        let mut fake = speaker.server.fake();
        fake.info_body = status_flags_body(0x244);
        fake.hap
            .answers
            .push((("/pair-verify", 1), Answer::Error(2)));
    }
    let (seen, _) = speaker.first_error(speaker.device.clone(), case);
    assert_eq!(seen, [ErrorKind::PairingRequired]);

    speaker
        .server
        .fake()
        .hap
        .answers
        .push((("/pair-verify", 1), Answer::Error(2)));
    speaker.sender.start_pairing(speaker.device.clone());
    let (events, sender, key) = (&mut speaker.events, &speaker.sender, &speaker.key);
    let pin_requested = |event: &PairingEvent| *event == PairingEvent::PinRequested;
    assert!(wait_pairing(events, sender, key, 2, pin_requested).is_some());
    sender.submit_pin(key, "4821").expect("digits");
    let kept = wait_pairing(events, sender, key, 1, |event| {
        matches!(event, PairingEvent::PairedUnverified(_))
    });
    let Some(PairingEvent::PairedUnverified(credentials)) = kept else {
        panic!("{:?}", pairing_events(events, key));
    };
    let failed = |event: &PairingEvent| matches!(event, PairingEvent::Failed { .. });
    assert!(wait_pairing(events, sender, key, 1, failed).is_some());
    speaker.options.homekit_credentials = Some(credentials);
    speaker.server.fake().info_body = status_flags_body(0x4c);
    speaker.verifies_and_plays(case);
    speaker.sender.shutdown();
}
