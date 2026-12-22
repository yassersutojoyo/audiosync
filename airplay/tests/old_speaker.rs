//! AirPlay 1 speakers that end the connection on a request they can't take,
//! over loopback fake receivers: what the sender reports, and what its debug
//! log says of each session (P267). Most fakes give the sequence of a user's
//! log: a `Server` header, a close, another close at the retry, then a while
//! in which the speaker refuses every connect.

mod common;

use std::time::Duration;

use audiosync_airplay::error::{ErrorKind, SessionError, UnreachableCause};
use audiosync_airplay::rtsp::Method;
use audiosync_airplay::secret::Secret;
use audiosync_airplay::sender::{Sender, SenderConfig, SpeakerEvent, SpeakerOptions, SpeakerState};
use audiosync_airplay::volume::Volume;

use common::PasswordGate;
use common::net::{Behavior, DiesOn, Events, HostAudio, NetReceiver, wait_until};

const LONG: Duration = Duration::from_secs(20);
/// One second of the retry schedule.
const UNIT: Duration = Duration::from_millis(50);
/// Longer than Windows takes to report a refused connect, about 2 s.
const AWAY: Duration = Duration::from_secs(4);

const SERVER: &str = "AirTunes/130.14";
const RECORD: &str =
    "record [et: 0,1; ek: 1; cn: 0,1; tp: TCP,UDP; am: Speaker1,1; vs: 130.14; sf: -; pw: false]";

/// The TXT strings of such a speaker with these `cn` and `et`.
fn txt(cn: &'static str, et: &'static str) -> [&'static str; 11] {
    [
        "txtvers=1",
        "ch=2",
        cn,
        et,
        "ek=1",
        "sr=44100",
        "ss=16",
        "tp=TCP,UDP",
        "am=Speaker1,1",
        "vs=130.14",
        "pw=false",
    ]
}

fn start() -> (Sender, HostAudio) {
    let config = SenderConfig {
        retry_unit: UNIT,
        ..SenderConfig::default()
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    (sender, HostAudio::start(writer))
}

fn errors(events: &[SpeakerEvent]) -> Vec<&SessionError> {
    events
        .iter()
        .filter_map(|event| match event {
            SpeakerEvent::Error(error) => Some(&error.error),
            _ => None,
        })
        .collect()
}

fn traces(events: &[SpeakerEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            SpeakerEvent::Trace(line) => Some(line.as_str()),
            _ => None,
        })
        .collect()
}

/// Plays to a speaker that dies on `dies_on` until it closed three times,
/// refusing connects for `away` after the second, and checks that each
/// close names `out`, the request it left unanswered.
fn closes_three_times(
    dies_on: DiesOn,
    txt: &[&str],
    away: Option<Duration>,
    out: (Method, &str),
) -> Vec<SpeakerEvent> {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(dies_on),
        away_after: away.map(|time| (2, time)),
        server: Some(SERVER.to_owned()),
        ..Behavior::default()
    });
    let (sender, _host) = start();
    let mut options = SpeakerOptions::new(Volume::Db(-20.0));
    options.trace = true;
    let device = receiver.device(1, txt);
    let key = device.key.clone();
    sender.add_speaker(device, options);

    let mut events = Events::default();
    let closed_thrice = wait_until(LONG, || {
        events.drain(&sender);
        let seen = events.of(&key);
        let lost = errors(&seen)
            .iter()
            .filter(|error| error.kind == ErrorKind::Lost)
            .count();
        lost >= 3
    });
    let seen = events.of(&key);
    assert!(closed_thrice, "{seen:?}");
    assert!(receiver.log().audio.is_empty(), "no packet is sent");
    assert!(
        seen.contains(&SpeakerEvent::Server(SERVER.to_owned())),
        "{seen:?}"
    );

    let mut kinds: Vec<ErrorKind> = errors(&seen).iter().map(|error| error.kind).collect();
    assert_eq!(kinds[..2], [ErrorKind::Lost, ErrorKind::Lost], "{seen:?}");
    kinds.dedup();
    if away.is_some() {
        assert_eq!(
            kinds,
            [ErrorKind::Lost, ErrorKind::Unreachable, ErrorKind::Lost],
            "{seen:?}"
        );
    } else {
        assert_eq!(kinds, [ErrorKind::Lost], "{seen:?}");
    }

    let (method, name) = out;
    for error in errors(&seen) {
        if error.kind == ErrorKind::Lost {
            assert_eq!(error.method, Some(method), "{error}");
        } else {
            assert_eq!(error.unreachable, Some(UnreachableCause::Refused));
        }
    }
    let lines = traces(&seen);
    let request = format!("{name} request: CSeq ");
    assert!(
        lines.iter().any(|line| line.starts_with(&request)),
        "{lines:#?}"
    );
    let unanswered = format!(": {name} (CSeq ");
    assert!(
        lines.iter().any(|line| line.contains(&unanswered)),
        "{lines:#?}"
    );
    seen
}

// covers: P267
#[test]
fn a_speaker_that_dies_on_an_announce_without_a_key_closes_stays_away_and_closes_again() {
    let seen = closes_three_times(
        DiesOn::PlainAnnounce,
        &txt("cn=0,1", "et=0,1"),
        Some(AWAY),
        (Method::Announce, "ANNOUNCE"),
    );
    let lines = traces(&seen);
    assert_eq!(lines.first(), Some(&RECORD), "{lines:#?}");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("connect failed after ") && line.contains(" ms: refused")),
        "{lines:#?}"
    );
}

// The answer lets the sender go on, so SETUP is out when the close comes.
// covers: P267
#[test]
fn a_speaker_that_answers_an_announce_without_a_key_and_then_dies_leaves_setup_unanswered() {
    closes_three_times(
        DiesOn::PlainAnnounceAnswered,
        &txt("cn=0,1", "et=0,1"),
        None,
        (Method::Setup, "SETUP"),
    );
}

// ANNOUNCE goes out with the OPTIONS answer, so it is out at this close too.
// covers: P267
#[test]
fn a_speaker_that_dies_on_an_unchallenged_options_leaves_announce_unanswered() {
    closes_three_times(
        DiesOn::UnchallengedOptions,
        &txt("cn=0,1", "et=0,1"),
        None,
        (Method::Announce, "ANNOUNCE"),
    );
}

// covers: P267
#[test]
fn a_speaker_that_dies_on_a_sender_other_than_itunes_leaves_announce_unanswered() {
    closes_three_times(
        DiesOn::UnknownSender,
        &txt("cn=0,1", "et=0,1"),
        Some(AWAY),
        (Method::Announce, "ANNOUNCE"),
    );
}

// covers: P267
#[test]
fn a_speaker_that_dies_on_pcm_without_an_fmtp_line_leaves_announce_unanswered() {
    closes_three_times(
        DiesOn::AnnounceWithoutFmtp,
        &txt("cn=0", "et=0,1"),
        Some(AWAY),
        (Method::Announce, "ANNOUNCE"),
    );
}

// covers: P267
#[test]
fn a_speaker_that_dies_on_auth_setup_leaves_it_unanswered() {
    closes_three_times(
        DiesOn::AuthSetup,
        &txt("cn=0,1", "et=0,4"),
        Some(AWAY),
        (Method::Post, "POST /auth-setup"),
    );
}

// covers: P267
#[test]
fn the_debug_log_shows_each_request_and_answer_and_no_password_or_address() {
    let locked = || {
        NetReceiver::start(Behavior {
            gate: Some(PasswordGate::new("hunter2")),
            ..Behavior::default()
        })
    };
    let (logged, silent) = (locked(), locked());
    let (sender, _host) = start();
    let mut events = Events::default();
    let mut keys = Vec::new();
    for (id, receiver, trace) in [(1, &logged, true), (2, &silent, false)] {
        let mut options = SpeakerOptions::new(Volume::Db(-20.0));
        options.password = Some(Secret::from("hunter2"));
        options.trace = trace;
        let device = receiver.device(id, &txt("cn=0,1", "et=0,1"));
        keys.push(device.key.clone());
        sender.add_speaker(device, options);
    }
    for key in &keys {
        let playing = events.wait_state(&sender, key, 1, LONG, |state| {
            *state == SpeakerState::Playing
        });
        assert!(playing.is_some(), "{:?}", events.of(key));
    }

    let seen = events.of(&keys[0]);
    let lines = traces(&seen);
    let wanted = [
        RECORD,
        "OPTIONS request: CSeq 0 [CSeq, ",
        "OPTIONS answer: status 401, CSeq 0 [",
        "OPTIONS request: CSeq 1 [CSeq, Authorization, ",
        "OPTIONS answer: status 200, CSeq 1 [",
        "ANNOUNCE request: CSeq 2 [CSeq, Content-Type, ",
        "ANNOUNCE answer: status 200, CSeq 2 [",
        "SETUP request: CSeq 3 [CSeq, Transport, ",
        "SETUP answer: status 200, CSeq 3 [",
        "RECORD request: CSeq 4 [CSeq, ",
        "RECORD answer: status 200, CSeq 4 [",
    ];
    assert!(lines.len() >= wanted.len(), "{lines:#?}");
    for (line, wanted) in lines.iter().zip(wanted) {
        assert!(line.starts_with(wanted), "{wanted:?} in {lines:#?}");
    }
    assert!(
        lines[4].ends_with(
            ", Public: OPTIONS, ANNOUNCE, SETUP, RECORD, SET_PARAMETER, FLUSH, TEARDOWN"
        ),
        "{lines:#?}"
    );
    for line in &lines {
        for hidden in ["hunter2", "a1b2c3d4", "response=", "rtsp://", "127.0.0.1"] {
            assert!(!line.contains(hidden), "{line}");
        }
    }
    assert!(traces(&events.of(&keys[1])).is_empty(), "the switch is off");
}

/// Such a speaker plays once an ANNOUNCE carries a key and its IV. The
/// sender can't write that form (P59), so both tests fail until it can.
fn plays_with_a_key(dies_on: DiesOn, away_after: Option<(usize, Duration)>) {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(dies_on),
        away_after,
        server: Some(SERVER.to_owned()),
        ..Behavior::default()
    });
    let (sender, _host) = start();
    let device = receiver.device(1, &txt("cn=0,1", "et=0,1"));
    let key = device.key.clone();
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    let mut events = Events::default();
    let playing = events.wait_state(&sender, &key, 1, LONG, |state| {
        *state == SpeakerState::Playing
    });
    assert!(playing.is_some(), "{:?}", events.of(&key));
    assert!(
        wait_until(LONG, || !receiver.log().audio.is_empty()),
        "packets reach it"
    );
}

#[test]
fn a_speaker_that_dies_on_an_announce_without_a_key_plays_with_one() {
    plays_with_a_key(DiesOn::PlainAnnounce, Some((2, AWAY)));
}

#[test]
fn a_speaker_that_answers_an_announce_without_a_key_and_then_dies_plays_with_one() {
    plays_with_a_key(DiesOn::PlainAnnounceAnswered, None);
}
