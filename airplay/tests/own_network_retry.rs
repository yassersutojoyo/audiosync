//! A speaker whose connects fail on our own side is retried without the
//! schedule growing (P142). Windows refuses a connect to port 0 with
//! WSAEADDRNOTAVAIL, an error of our own side the test makes without
//! touching a network; Unix answers it with a refusal, so Windows only.
#![cfg(windows)]

mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use audiosync_airplay::discovery::{
    Device, DeviceId, DeviceKey, ScopedAddr, ServiceKind, ServiceRecord,
};
use audiosync_airplay::sender::{
    Sender, SenderConfig, SenderEvent, SpeakerEvent, SpeakerOptions, SpeakerState,
};
use audiosync_airplay::volume::Volume;

use common::net::{Events, HostAudio, serial};

const UNIT: Duration = Duration::from_millis(20);

// Windows takes about 0.5 s to report the refusal, so the test reads the
// waits the sender scheduled rather than the spacing of the connects.
// covers: P142
#[test]
fn own_side_connect_failures_do_not_grow_the_schedule() {
    let _serial = serial();
    let config = SenderConfig {
        retry_unit: UNIT,
        ..SenderConfig::default()
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    let _host = HostAudio::start(writer);
    let mut events = Events::default();
    let id = DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 7]);
    let key = DeviceKey::Id(id);
    let record = ServiceRecord {
        kind: ServiceKind::Raop,
        instance: format!("{id}@Speaker 7"),
        host: format!("speaker-{}.local", 7),
        port: 0,
        txt: [
            "txtvers=1",
            "ch=2",
            "cn=0",
            "et=0",
            "sr=44100",
            "ss=16",
            "tp=UDP",
        ]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect(),
        addresses: vec![ScopedAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST))],
    };
    let device = Device::from_records(key.clone(), Some(&record), None).expect("device");
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    let seventh = events.wait_state(&sender, &key, 7, Duration::from_secs(10), |s| {
        *s == SpeakerState::Connecting
    });
    assert!(seventh.is_some(), "{:?}", events.of(&key));
    let waits: Vec<Duration> = events
        .seen
        .iter()
        .filter_map(|(seen, event)| match event {
            SenderEvent::Speaker {
                key: k,
                event: SpeakerEvent::Error(error),
            } if *k == key => error.retry_at.map(|at| at.saturating_duration_since(*seen)),
            _ => None,
        })
        .collect();
    assert!(waits.len() >= 6, "{waits:?}");
    assert!(
        waits.iter().all(|wait| *wait <= 5 * UNIT),
        "the waits grew: {waits:?}"
    );
}
