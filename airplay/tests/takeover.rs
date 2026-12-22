//! A receiver another sender takes over (P249), over loopback sockets.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use audiosync_airplay::ap2::bodies;
use audiosync_airplay::discovery::{
    BrowseEvent, Browser, Device, DeviceId, DeviceKey, ScopedAddr, ServiceKind, ServiceRecord,
};
use audiosync_airplay::error::UserReason;
use audiosync_airplay::rtsp::Method;
use audiosync_airplay::sender::{
    ReceiverEvent, Sender, SenderConfig, SenderEvent, SpeakerEvent, SpeakerOptions, SpeakerState,
};
use audiosync_airplay::takeover::TakeoverReport;
use audiosync_airplay::targets::{Member, Target, TargetId, TargetKind};
use audiosync_airplay::volume::Volume;
use plist::Value;

use common::net::{Behavior, Events, HostAudio, NetReceiver, serial};

const LONG: Duration = Duration::from_secs(15);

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

const PI: &str = "5c1d6a7e-0000-4000-8000-00000000aaaa";
const FOREIGN: &str = "9f8e7d6c-1111-4222-8333-444455556666";

/// A browser the test feeds while the sender runs.
#[derive(Clone, Default)]
struct Script(Arc<Mutex<VecDeque<BrowseEvent>>>);

impl Script {
    fn push(&self, event: BrowseEvent) {
        self.0.lock().expect("script").push_back(event);
    }
}

impl Browser for Script {
    fn poll_event(&mut self) -> Option<BrowseEvent> {
        self.0.lock().expect("script").pop_front()
    }
}

/// The `_airplay._tcp` record of receiver `n`, advertising group `gid`.
fn airplay_record(receiver: &NetReceiver, n: u8, gid: &str) -> ServiceRecord {
    let txt = [
        "features=0x0,0x4000".to_owned(),
        "flags=0x4".to_owned(),
        "model=AudioAccessory5,1".to_owned(),
        format!("deviceid=02:00:5E:00:53:{n:02X}"),
        format!("pi={PI}"),
        format!("gid={gid}"),
    ];
    ServiceRecord {
        kind: ServiceKind::AirPlay,
        instance: format!("Speaker {n}"),
        host: format!("speaker-{n}.local"),
        port: receiver.address.port(),
        txt: txt.into_iter().map(String::into_bytes).collect(),
        addresses: vec![ScopedAddr::new(receiver.address.ip())],
    }
}

fn retries_or_connects(events: &Events, key: &DeviceKey, skip: usize) -> Vec<SpeakerEvent> {
    events
        .of(key)
        .into_iter()
        .skip(skip)
        .filter(|event| {
            matches!(
                event,
                SpeakerEvent::State(SpeakerState::Retrying { .. } | SpeakerState::Connecting)
            )
        })
        .collect()
}

fn takeovers(events: &Events, key: &DeviceKey) -> Vec<TakeoverReport> {
    events
        .of(key)
        .into_iter()
        .filter_map(|event| match event {
            SpeakerEvent::Takeover(report) => Some(report),
            _ => None,
        })
        .collect()
}

fn stopped(events: &Events, key: &DeviceKey) -> bool {
    events.seen.iter().any(|(_, event)| {
        matches!(event, SenderEvent::Speaker { key: k, event: SpeakerEvent::State(SpeakerState::Stopped) }
            if k == key)
    })
}

/// The `GET /info` requests the receiver got: the probe's (P249 (b)).
fn info_requests(receiver: &NetReceiver) -> usize {
    let log = receiver.log();
    let probes = log.requests.iter().filter(|(_, request)| {
        request.method == Method::Get && request.uri == "/info" && request.body.is_empty()
    });
    probes.count()
}

/// Drains events until `until`.
fn watch(events: &mut Events, sender: &Sender, until: Instant) {
    while Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
        events.drain(sender);
    }
}

struct Rig {
    receiver: NetReceiver,
    sender: Sender,
    _host: HostAudio,
    events: Events,
    script: Script,
    key: DeviceKey,
    device: Device,
}

/// A speaker playing over AirPlay 1 whose `_airplay._tcp` record advertises
/// its own `pi` as `gid`, with the evidence window `window`.
fn playing(window: Duration) -> Rig {
    playing_with(Some(window))
}

/// As [`playing`]; with no evidence window the receiver's close is a plain
/// loss, retried on the P142 schedule.
fn playing_with(evidence_window: Option<Duration>) -> Rig {
    let receiver = NetReceiver::start(Behavior::default());
    let config = SenderConfig {
        evidence_window,
        ..SenderConfig::default()
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    let host = HostAudio::start(writer);
    let mut events = Events::default();
    let script = Script::default();
    sender.start_discovery_with(Box::new(script.clone()));
    let key = DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 1]));
    let raop = receiver.record(1, PCM_TXT);
    let airplay = airplay_record(&receiver, 1, PI);
    script.push(BrowseEvent::Resolved(raop.clone()));
    script.push(BrowseEvent::Resolved(airplay.clone()));
    let device = Device::from_records(key.clone(), Some(&raop), Some(&airplay)).expect("device");
    sender.add_speaker(device.clone(), SpeakerOptions::new(Volume::Db(-20.0)));
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    Rig {
        receiver,
        sender,
        _host: host,
        events,
        script,
        key,
        device,
    }
}

// T1 and T10: the receiver closes our connection with no TEARDOWN and
// republishes its TXT with another sender's group within 0.5 s: Taken, and
// no attempt follows, also after the window and once it shows free again.
// covers: P249
#[test]
fn a_receiver_taken_by_another_sender_is_not_connected_again() {
    let _serial = serial();
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        script,
        key,
        ..
    } = playing(Duration::from_secs(2));
    let seen = events.of(&key).len();
    let connections = a.log().connections.len();

    a.kill();
    let closed = Instant::now();
    thread::sleep(Duration::from_millis(200));
    script.push(BrowseEvent::Resolved(airplay_record(&a, 1, FOREIGN)));
    watch(&mut events, &sender, closed + Duration::from_secs(3));
    script.push(BrowseEvent::Resolved(airplay_record(&a, 1, PI)));
    watch(&mut events, &sender, closed + Duration::from_secs(5));
    assert_eq!(
        retries_or_connects(&events, &key, seen),
        [],
        "{:?}",
        &events.of(&key)[seen..]
    );
    assert_eq!(a.log().connections.len(), connections + 1);
    assert_eq!(info_requests(&a), 1);
    assert_eq!(
        takeovers(&events, &key),
        [
            TakeoverReport::ClosedByReceiver,
            TakeoverReport::Taken {
                group: Some(FOREIGN.to_owned())
            }
        ]
    );
    assert!(!stopped(&events, &key));
    sender.shutdown();
}

// T3: the receiver closes our connection and its TXT never changes, but
// the one `GET /info` on a connection of its own reports bit 17 with
// another sender's gid: Taken inside the window, and no attempt follows.
// covers: P249
#[test]
fn an_info_probe_finds_the_sender_that_took_the_receiver() {
    let _serial = serial();
    let window = Duration::from_secs(3);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        ..
    } = playing(window);
    let seen = events.of(&key).len();
    let connections = a.log().connections.len();
    let info = [
        ("statusFlags", Value::Integer(0x20004.into())),
        ("gid", Value::String(FOREIGN.to_owned())),
        ("pi", Value::String(PI.to_owned())),
    ];
    let info = info.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    a.behavior().info = Some(bodies::binary(Value::Dictionary(info)));

    a.kill();
    let closed = Instant::now();
    watch(
        &mut events,
        &sender,
        closed + window + Duration::from_secs(1),
    );
    assert_eq!(
        retries_or_connects(&events, &key, seen),
        [],
        "{:?}",
        &events.of(&key)[seen..]
    );
    assert_eq!(a.log().connections.len(), connections + 1);
    assert_eq!(info_requests(&a), 1);
    assert_eq!(
        takeovers(&events, &key),
        [
            TakeoverReport::ClosedByReceiver,
            TakeoverReport::Taken {
                group: Some(FOREIGN.to_owned())
            }
        ]
    );
    sender.shutdown();
}

// The same probe answered with the receiver's own `gid`, in the form its
// `tsid` gives a pair member, is no other sender's.
// covers: P249, P173
#[test]
fn an_info_probe_that_shows_a_members_own_gid_form_is_no_evidence() {
    let _serial = serial();
    const TSID: &str = "7e6d5c4b-2222-4333-8444-555566667777";
    let window = Duration::from_millis(1500);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        script,
        key,
        ..
    } = playing(window);
    let mut record = airplay_record(&a, 1, TSID);
    for entry in [format!("tsid={TSID}"), "gpn=Kitchen".to_owned()] {
        record.txt.push(entry.into_bytes());
    }
    script.push(BrowseEvent::Resolved(record));
    watch(
        &mut events,
        &sender,
        Instant::now() + Duration::from_millis(500),
    );
    let info = [
        ("statusFlags", Value::Integer(0x20004.into())),
        ("gid", Value::String(format!("{TSID}+1+{FOREIGN}"))),
        ("pi", Value::String(PI.to_owned())),
    ];
    let info = info.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    a.behavior().info = Some(bodies::binary(Value::Dictionary(info)));

    a.kill();
    watch(
        &mut events,
        &sender,
        Instant::now() + window + Duration::from_secs(1),
    );
    assert_eq!(info_requests(&a), 1);
    assert_eq!(
        takeovers(&events, &key),
        [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence]
    );
    sender.shutdown();
}

// T4 and T6: a close with no evidence makes no attempt inside the window
// and reports no evidence at its end. The host's word starts a session no
// earlier; a Busy answer to it is Taken, with no further attempt.
// covers: P249, P137
#[test]
fn a_close_with_no_evidence_waits_for_the_host_and_a_busy_retry_is_taken() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        device,
        ..
    } = playing(window);
    let seen = events.of(&key).len();
    let connections = a.log().connections.len();

    a.kill();
    let closed = Instant::now();
    watch(
        &mut events,
        &sender,
        closed + window + Duration::from_secs(1),
    );
    assert_eq!(
        retries_or_connects(&events, &key, seen),
        [],
        "{:?}",
        &events.of(&key)[seen..]
    );
    assert_eq!(a.log().connections.len(), connections + 1);
    assert_eq!(info_requests(&a), 1);
    assert_eq!(
        takeovers(&events, &key),
        [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence]
    );

    a.behavior().status.insert("ANNOUNCE".to_owned(), 453);
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    let asked = Instant::now();
    watch(&mut events, &sender, asked + Duration::from_secs(4));
    assert_eq!(a.log().connections.len(), connections + 2);
    assert_eq!(
        takeovers(&events, &key).last(),
        Some(&TakeoverReport::Taken { group: None })
    );
    assert!(!stopped(&events, &key));
    sender.shutdown();
}

// The host takes a speaker back for fresh sound by removing and adding it:
// a Busy answer after that still follows the receiver's close, so it is
// Taken (P249).
// covers: P249
#[test]
fn a_busy_answer_after_a_take_back_is_still_taken() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        device,
        ..
    } = playing(window);
    a.kill();
    let closed = Instant::now();
    watch(
        &mut events,
        &sender,
        closed + window + Duration::from_secs(1),
    );
    assert_eq!(
        takeovers(&events, &key),
        [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence]
    );

    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );
    let seen = events.of(&key).len();
    a.behavior().status.insert("ANNOUNCE".to_owned(), 453);
    let mut options = SpeakerOptions::new(Volume::Db(-20.0));
    options.take_back = true;
    sender.add_speaker(device, options);
    watch(
        &mut events,
        &sender,
        Instant::now() + Duration::from_secs(4),
    );
    assert_eq!(
        takeovers(&events, &key).last(),
        Some(&TakeoverReport::Taken { group: None }),
        "{:?}",
        &events.of(&key)[seen..]
    );
    let retries = events.of(&key)[seen..]
        .iter()
        .filter(|event| matches!(event, SpeakerEvent::State(SpeakerState::Retrying { .. })))
        .count();
    assert_eq!(retries, 0);
    sender.shutdown();
}

/// A stereo pair playing on two receivers, Member 1 and Member 2.
struct PairRig {
    receivers: [NetReceiver; 2],
    sender: Sender,
    _host: HostAudio,
    events: Events,
    script: Script,
    pair: Target,
    keys: [DeviceKey; 2],
}

impl PairRig {
    fn plays(&mut self, member: usize, nth: usize) -> bool {
        let key = &self.keys[member];
        let playing = |s: &SpeakerState| *s == SpeakerState::Playing;
        self.events
            .wait_state(&self.sender, key, nth, LONG, playing)
            .is_some()
    }

    fn watch(&mut self, time: Duration) {
        watch(&mut self.events, &self.sender, Instant::now() + time);
    }

    fn takeovers(&self, member: usize) -> Vec<TakeoverReport> {
        takeovers(&self.events, &self.keys[member])
    }

    /// The states Member `member` reached after its first `skip` events.
    fn states(&self, member: usize, skip: usize) -> Vec<SpeakerState> {
        let events = self.events.of(&self.keys[member]).into_iter().skip(skip);
        events
            .filter_map(|event| match event {
                SpeakerEvent::State(state) => Some(state),
                _ => None,
            })
            .collect()
    }

    fn seen(&self, member: usize) -> usize {
        self.events.of(&self.keys[member]).len()
    }
}

fn playing_pair(window: Duration) -> PairRig {
    let receivers = [(); 2].map(|()| NetReceiver::start(Behavior::default()));
    let config = SenderConfig {
        evidence_window: Some(window),
        ..SenderConfig::default()
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    let _host = HostAudio::start(writer);
    let script = Script::default();
    sender.start_discovery_with(Box::new(script.clone()));
    let members = [1u8, 2].map(|n| {
        let receiver = &receivers[usize::from(n) - 1];
        let raop = receiver.record(n, PCM_TXT);
        let airplay = airplay_record(receiver, n, PI);
        script.push(BrowseEvent::Resolved(raop.clone()));
        script.push(BrowseEvent::Resolved(airplay.clone()));
        let key = DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, n]));
        let device =
            Device::from_records(key.clone(), Some(&raop), Some(&airplay)).expect("device");
        Member {
            key,
            name: format!("Member {n}"),
            device: Some(Box::new(device)),
        }
    });
    let keys = members.each_ref().map(|member| member.key.clone());
    let pair = Target {
        id: TargetId {
            kind: TargetKind::StereoPair,
            key: "a1b2c3d4".to_owned(),
        },
        name: "Kitchen".to_owned(),
        members: members.to_vec(),
        leader: Some(keys[0].clone()),
        control: None,
        expected_members: Some(2),
        partner_unreachable: false,
    };
    sender.add_target(pair.clone(), pair_options(), |_, _| {});
    let mut rig = PairRig {
        receivers,
        sender,
        _host,
        events: Events::default(),
        script,
        pair,
        keys,
    };
    assert!(rig.plays(0, 1) && rig.plays(1, 1));
    rig
}

fn pair_options() -> SpeakerOptions {
    SpeakerOptions::new(Volume::Db(-20.0))
}

// One member's receiver closes (a HomePod restarts) and its partner plays
// on: the retry starts only the member that closed.
// covers: P181, P249
#[test]
fn a_closed_pair_member_is_retried_alone() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let mut rig = playing_pair(window);
    let partner = rig.seen(1);
    rig.receivers[0].kill();
    rig.watch(window + Duration::from_secs(1));
    let reports = [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence];
    assert_eq!(rig.takeovers(0), reports);

    rig.sender.retry_closed(&rig.keys[0]);
    assert!(rig.plays(0, 2), "{:?}", rig.events.of(&rig.keys[0]));
    rig.watch(Duration::from_secs(1));
    assert_eq!(rig.states(1, partner), [], "the partner plays on");
    let sessions = |receiver: &NetReceiver| {
        let log = receiver.log();
        let announces = log
            .requests
            .iter()
            .filter(|(_, r)| r.method == Method::Announce);
        announces.count()
    };
    assert_eq!(rig.receivers.each_ref().map(sessions), [2, 1]);
    rig.sender.shutdown();
}

// Both members close, the second while the first one's window runs: each
// waits out its own, and a retry keeps its close, so Busy is Taken.
// covers: P181, P249
#[test]
fn a_closed_pair_member_waits_out_its_own_window() {
    let _serial = serial();
    let window = Duration::from_secs(3);
    let mut rig = playing_pair(window);
    rig.receivers[0].kill();
    rig.watch(Duration::from_millis(1500));
    let closed = rig.seen(1);
    rig.receivers[1].kill();
    rig.watch(Duration::from_secs(2));
    assert_eq!(rig.takeovers(0).last(), Some(&TakeoverReport::NoEvidence));
    for key in &rig.keys {
        rig.sender.retry_closed(key);
    }
    assert!(rig.plays(0, 2), "{:?}", rig.events.of(&rig.keys[0]));
    assert_eq!(rig.states(1, closed), [], "a start inside its window");

    rig.watch(Duration::from_secs(2));
    assert_eq!(rig.takeovers(1).last(), Some(&TakeoverReport::NoEvidence));
    let mut behavior = rig.receivers[1].behavior();
    behavior.status.insert("ANNOUNCE".to_owned(), 453);
    drop(behavior);
    rig.sender.retry_closed(&rig.keys[1]);
    rig.watch(Duration::from_secs(2));
    let taken = TakeoverReport::Taken { group: None };
    assert_eq!(rig.takeovers(1).last(), Some(&taken));
    rig.sender.shutdown();
}

// A pair let go and taken back for fresh sound starts whole: a Busy answer
// of the member that closed still follows its close, so it is Taken as a
// single speaker's is (P249, S482).
// covers: P249, P181
#[test]
fn a_busy_pair_member_after_the_pairs_take_back_is_still_taken() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let mut rig = playing_pair(window);
    rig.receivers[0].kill();
    rig.watch(window + Duration::from_secs(1));
    let reports = [TakeoverReport::ClosedByReceiver, TakeoverReport::NoEvidence];
    assert_eq!(rig.takeovers(0), reports);

    rig.sender.remove_target(&rig.pair.id);
    for key in &rig.keys {
        let stopped = |s: &SpeakerState| *s == SpeakerState::Stopped;
        let stop = rig.events.wait_state(&rig.sender, key, 1, LONG, stopped);
        assert!(stop.is_some());
    }
    let seen = rig.seen(0);
    let mut behavior = rig.receivers[0].behavior();
    behavior.status.insert("ANNOUNCE".to_owned(), 453);
    drop(behavior);
    let mut options = pair_options();
    options.take_back = true;
    rig.sender.add_target(rig.pair.clone(), options, |_, _| {});
    assert!(rig.plays(1, 2));
    rig.watch(Duration::from_secs(4));
    let states = rig.states(0, seen);
    let taken = TakeoverReport::Taken { group: None };
    assert_eq!(rig.takeovers(0).last(), Some(&taken), "{states:?}");
    let retried = |s: &SpeakerState| matches!(s, SpeakerState::Retrying { .. });
    assert!(!states.iter().any(retried), "{states:?}");
    rig.sender.shutdown();
}

// A pair and the home theater group of the same speakers are both on and
// another sender takes one member: once the pair lets it go the group plays
// the other one only, until the host starts the group itself.
// covers: P181, P249
#[test]
fn a_taken_member_is_left_alone_by_every_other_target_that_has_it() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let mut rig = playing_pair(window);
    let mut group = rig.pair.clone();
    group.id.kind = TargetKind::HomeTheater;
    let target = group.clone();
    rig.sender.add_target(target, pair_options(), |_, _| {});
    rig.receivers[0].kill();
    rig.watch(window + Duration::from_secs(1));
    let mut behavior = rig.receivers[0].behavior();
    behavior.status.insert("ANNOUNCE".to_owned(), 453);
    drop(behavior);
    rig.sender.retry_closed(&rig.keys[0]);
    rig.watch(Duration::from_secs(2));
    let taken = TakeoverReport::Taken { group: None };
    assert_eq!(rig.takeovers(0).last(), Some(&taken));

    let seen = rig.seen(0);
    rig.sender.remove_target(&rig.pair.id);
    assert!(rig.plays(1, 2), "{:?}", rig.events.of(&rig.keys[1]));
    rig.watch(Duration::from_secs(1));
    assert_eq!(rig.states(0, seen), [SpeakerState::Stopped]);

    rig.sender.remove_target(&group.id);
    rig.receivers[0].behavior().status.remove("ANNOUNCE");
    rig.sender.add_target(group, pair_options(), |_, _| {});
    assert!(rig.plays(0, 2), "{:?}", rig.events.of(&rig.keys[0]));
    rig.sender.shutdown();
}

// Another sender took one member and it is off the network when the host
// starts the pair again: the other one plays, and it joins once it is back,
// as any member out of view does.
// covers: P181, P249
#[test]
fn a_taken_member_out_of_view_joins_the_pair_started_again() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let mut rig = playing_pair(window);
    rig.receivers[0].kill();
    rig.watch(window + Duration::from_secs(1));
    let mut behavior = rig.receivers[0].behavior();
    behavior.status.insert("ANNOUNCE".to_owned(), 453);
    drop(behavior);
    rig.sender.retry_closed(&rig.keys[0]);
    rig.watch(Duration::from_secs(2));
    let taken = TakeoverReport::Taken { group: None };
    assert_eq!(rig.takeovers(0).last(), Some(&taken));
    rig.sender.remove_target(&rig.pair.id);

    let records = [
        rig.receivers[0].record(1, PCM_TXT),
        airplay_record(&rig.receivers[0], 1, PI),
    ];
    for record in &records {
        rig.script.push(BrowseEvent::Removed {
            kind: record.kind,
            instance: record.instance.clone(),
        });
    }
    let gone = rig.events.wait_for(&rig.sender, LONG, |event| {
        matches!(event, SenderEvent::Receiver(ReceiverEvent::Gone(key)) if *key == rig.keys[0])
    });
    assert!(gone.is_some());
    rig.receivers[0].behavior().status.remove("ANNOUNCE");
    let mut pair = rig.pair.clone();
    pair.members[0].device = None;
    let mut options = pair_options();
    options.take_back = true;
    rig.sender.add_target(pair, options, |_, _| {});
    assert!(rig.plays(1, 2), "{:?}", rig.events.of(&rig.keys[1]));

    for record in records {
        rig.script.push(BrowseEvent::Resolved(record));
    }
    assert!(rig.plays(0, 2), "{:?}", rig.events.of(&rig.keys[0]));
    rig.sender.shutdown();
}

// The user switches the speaker off and on after a close with no
// evidence: the close is forgotten, so a Busy answer is the ordinary one,
// retried (P249, P142).
// covers: P249
#[test]
fn a_busy_answer_after_the_users_switch_on_is_plain_busy() {
    let _serial = serial();
    let window = Duration::from_millis(1500);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        device,
        ..
    } = playing(window);
    a.kill();
    watch(
        &mut events,
        &sender,
        Instant::now() + window + Duration::from_secs(1),
    );
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some()
    );
    let seen = events.of(&key).len();
    a.behavior().status.insert("ANNOUNCE".to_owned(), 453);
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    watch(
        &mut events,
        &sender,
        Instant::now() + Duration::from_secs(4),
    );
    let after = &events.of(&key)[seen..];
    assert!(
        !after
            .iter()
            .any(|event| matches!(event, SpeakerEvent::Takeover(_))),
        "{after:?}"
    );
    assert!(
        after.iter().any(|event| matches!(event,
            SpeakerEvent::Error(e) if e.reason == UserReason::Busy && e.retry_at.is_some())),
        "{after:?}"
    );
    sender.shutdown();
}

// A release ends the session as a deselect does: TEARDOWN, then Stopped,
// with no error and no retry (P250).
// covers: P250
#[test]
fn a_released_speaker_gets_a_teardown_and_no_retry() {
    let _serial = serial();
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        ..
    } = playing(Duration::from_secs(2));
    let seen = events.of(&key).len();
    let connections = a.log().connections.len();
    sender.remove_speaker(&key);
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Stopped)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    watch(
        &mut events,
        &sender,
        Instant::now() + Duration::from_secs(3),
    );
    assert_eq!(a.log().count("TEARDOWN"), 1);
    assert_eq!(a.log().connections.len(), connections);
    assert_eq!(retries_or_connects(&events, &key, seen), []);
    assert!(
        !events
            .of(&key)
            .iter()
            .skip(seen)
            .any(|event| matches!(event, SpeakerEvent::Error(_) | SpeakerEvent::Takeover(_)))
    );
    sender.shutdown();
}

/// After a close with no evidence the host takes the speaker back; while
/// that session still tears down after a switch-off, the speaker is added
/// again with `take_back`, and the receiver answers 453. Returns the events
/// after the second add.
fn readd_during_teardown(take_back: bool) -> Vec<SpeakerEvent> {
    let window = Duration::from_millis(1500);
    let Rig {
        receiver: a,
        sender,
        _host,
        mut events,
        key,
        device,
        ..
    } = playing(window);
    a.kill();
    watch(
        &mut events,
        &sender,
        Instant::now() + window + Duration::from_secs(1),
    );
    let announces = a.log().count("ANNOUNCE");
    a.behavior().status.insert("ANNOUNCE".to_owned(), 453);
    a.behavior()
        .answer_delay
        .insert("ANNOUNCE".to_owned(), Duration::from_millis(600));
    let mut back = SpeakerOptions::new(Volume::Db(-20.0));
    back.take_back = true;
    sender.add_speaker(device.clone(), back);
    assert!(common::net::wait_until(LONG, || a.log().count("ANNOUNCE") > announces));
    sender.remove_speaker(&key);
    let seen = events.of(&key).len();
    let mut options = SpeakerOptions::new(Volume::Db(-20.0));
    options.take_back = take_back;
    sender.add_speaker(device, options);
    watch(
        &mut events,
        &sender,
        Instant::now() + Duration::from_secs(4),
    );
    let after = events.of(&key)[seen..].to_vec();
    sender.shutdown();
    after
}

// The user switches the speaker off and on while its taken-back session
// still tears down: the close is forgotten, so a Busy answer is plain Busy
// (P249).
// covers: P249
#[test]
fn a_switch_on_during_teardown_reads_busy() {
    let _serial = serial();
    let after = readd_during_teardown(false);
    assert!(
        !after
            .iter()
            .any(|event| matches!(event, SpeakerEvent::Takeover(TakeoverReport::Taken { .. }))),
        "{after:?}"
    );
    assert!(
        after.iter().any(|event| matches!(event,
            SpeakerEvent::Error(e) if e.reason == UserReason::Busy)),
        "{after:?}"
    );
}

// The same re-add as a take-back still follows the receiver's close: Taken
// (P249).
// covers: P249
#[test]
fn a_take_back_during_teardown_reads_taken() {
    let _serial = serial();
    let after = readd_during_teardown(true);
    assert!(
        after.iter().any(|event| matches!(
            event,
            SpeakerEvent::Takeover(TakeoverReport::Taken { group: None })
        )),
        "{after:?}"
    );
}

/// The body of an `/info` answer with bit 17 and `gid`.
fn held_info(gid: &str) -> Vec<u8> {
    let info = [
        ("statusFlags", Value::Integer(0x20004.into())),
        ("gid", Value::String(gid.to_owned())),
        ("pi", Value::String(PI.to_owned())),
    ];
    let info = info.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    bodies::binary(Value::Dictionary(info))
}

/// Loses the session without the receiver's close of P249, then answers
/// every attempt Busy and `GET /info` with `info`, for `seconds`.
fn busy_after_loss(info: Vec<u8>, seconds: u64) -> (Rig, usize) {
    let mut rig = playing_with(None);
    let seen = rig.events.of(&rig.key).len();
    let busy = [("ANNOUNCE".to_owned(), 453)];
    rig.receiver.behavior().status.extend(busy);
    rig.receiver.behavior().info = Some(info);
    rig.receiver.kill();
    let until = Instant::now() + Duration::from_secs(seconds);
    watch(&mut rig.events, &rig.sender, until);
    (rig, seen)
}

// A Busy answer after a plain loss whose one `/info` probe shows another
// sender's group: Taken, and no attempt follows.
// covers: P266
#[test]
fn a_busy_answer_after_a_loss_with_a_foreign_group_is_taken() {
    let _serial = serial();
    let (rig, seen) = busy_after_loss(held_info(FOREIGN), 6);
    let after = &rig.events.of(&rig.key)[seen..];
    let foreign = SpeakerEvent::Takeover(TakeoverReport::Taken {
        group: Some(FOREIGN.to_owned()),
    });
    let Some(taken) = after.iter().position(|event| *event == foreign) else {
        panic!("{after:?}");
    };
    assert_eq!(
        retries_or_connects(&rig.events, &rig.key, seen + taken + 1),
        []
    );
    assert_eq!(info_requests(&rig.receiver), 1);
    rig.sender.shutdown();
}

// Without foreign evidence (bit 17 with the receiver's own `pi` as `gid`)
// a Busy answer after a plain loss is the ordinary one: each is probed
// once and the retries go on.
// covers: P266
#[test]
fn a_busy_answer_after_a_loss_without_evidence_is_retried() {
    let _serial = serial();
    let (rig, seen) = busy_after_loss(held_info(PI), 8);
    let after = &rig.events.of(&rig.key)[seen..];
    assert!(
        !after
            .iter()
            .any(|event| matches!(event, SpeakerEvent::Takeover(_))),
        "{after:?}"
    );
    let busy = after
        .iter()
        .filter(|event| {
            matches!(event,
            SpeakerEvent::Error(e) if e.reason == UserReason::Busy && e.retry_at.is_some())
        })
        .count();
    assert!(busy >= 2, "{after:?}");
    assert!((1..=busy).contains(&info_requests(&rig.receiver)));
    rig.sender.shutdown();
}
