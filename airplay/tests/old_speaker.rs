//! AirPlay 1 speakers that end the connection on a request they can't take,
//! over loopback fake receivers: what the sender reports, and what its debug
//! log says of each session (P267). Most fakes give the sequence of a user's
//! log: a `Server` header, a close, another close at the retry, then a while
//! in which the speaker refuses every connect. The last tests give the sender
//! the public half of a key pair of their own, so it tries the encrypted form
//! (P59).

mod common;

use std::sync::OnceLock;
use std::time::Duration;

use aes::Aes128;
use aes::cipher::{BlockModeDecrypt, KeyIvInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use getrandom::SysRng;
use rsa::PrivateKey;
use rsa::traits::PublicKeyParts;
use sha1::Sha1;

use audiosync_airplay::discovery::{Device, ServiceKind, ServiceRecord};
use audiosync_airplay::encrypted::ReceiverKey;
use audiosync_airplay::error::{ErrorKind, SessionError, UnreachableCause};
use audiosync_airplay::rtsp::{Method, Request};
use audiosync_airplay::sdp::Codec;
use audiosync_airplay::secret::Secret;
use audiosync_airplay::sender::{Sender, SenderConfig, SpeakerEvent, SpeakerOptions, SpeakerState};
use audiosync_airplay::volume::Volume;

use common::PasswordGate;
use common::net::{
    Behavior, DiesOn, Events, HostAudio, NetReceiver, host_frame_of, host_samples, wait_until,
};
use common::rig::decode;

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
    start_with(None, false)
}

fn start_with(receiver_key: Option<ReceiverKey>, airplay2: bool) -> (Sender, HostAudio) {
    let config = SenderConfig {
        retry_unit: UNIT,
        receiver_key,
        airplay2,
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

/// Made for these tests: the receivers' own private key is never in one (P59).
fn key_pair() -> &'static PrivateKey {
    static KEY: OnceLock<PrivateKey> = OnceLock::new();
    KEY.get_or_init(|| PrivateKey::new(&mut SysRng, 2048).expect("a key pair"))
}

/// A sender that wraps its keys for [`key_pair`].
fn start_with_a_key(airplay2: bool) -> (Sender, HostAudio) {
    let modulus = key_pair().n_bytes();
    let key = ReceiverKey(modulus[..].try_into().expect("256 bytes"));
    start_with(Some(key), airplay2)
}

fn announces(receiver: &NetReceiver) -> Vec<Request> {
    receiver
        .log()
        .requests
        .iter()
        .map(|(_, request)| request)
        .filter(|request| request.method == Method::Announce)
        .cloned()
        .collect()
}

fn has_key(announce: &Request) -> bool {
    String::from_utf8_lossy(&announce.body).contains("a=rsaaeskey:")
}

fn unpadded(text: &str) -> Vec<u8> {
    STANDARD_NO_PAD
        .decode(text)
        .expect("base64 without padding")
}

/// The last two lines of an ANNOUNCE's SDP: the wrapped key and the IV.
fn key_lines(announce: &Request) -> (&str, &str) {
    let body = std::str::from_utf8(&announce.body).expect("an SDP");
    let mut lines = body.lines().rev();
    let mut value = |name: &str| {
        lines
            .next()
            .and_then(|line| line.strip_prefix(name))
            .expect("a key line")
    };
    let iv = value("a=aesiv:");
    (value("a=rsaaeskey:"), iv)
}

fn decrypted(key: [u8; 16], iv: [u8; 16], payload: &[u8]) -> Vec<u8> {
    let mut payload = payload.to_vec();
    let (blocks, _) = aes::Block::slice_as_chunks_mut(&mut payload);
    cbc::Decryptor::<Aes128>::new(&key.into(), &iv.into()).decrypt_blocks(blocks);
    payload
}

/// Whether an ALAC payload is a run of the host's own frames.
fn is_host_audio(payload: &[u8]) -> bool {
    let frames = decode(Codec::Alac, payload);
    host_frame_of(frames[0]).is_some_and(|first| {
        (first..)
            .zip(&frames)
            .all(|(f, frame)| *frame == host_samples(f))
    })
}

/// Plays to a speaker that dies on an ANNOUNCE without a key until it heard
/// the host's audio, and returns every ANNOUNCE it got.
fn plays_with_a_key(behavior: Behavior, password: Option<&str>) -> Vec<Request> {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(DiesOn::PlainAnnounce),
        server: Some(SERVER.to_owned()),
        ..behavior
    });
    let (sender, _host) = start_with_a_key(false);
    let mut options = SpeakerOptions::new(Volume::Db(-20.0));
    options.trace = true;
    options.password = password.map(Secret::from);
    let device = receiver.device(1, &txt("cn=0,1", "et=0,1"));
    let key = device.key.clone();
    sender.add_speaker(device, options);
    let mut events = Events::default();
    let playing = events.wait_state(&sender, &key, 1, LONG, |state| {
        *state == SpeakerState::Playing
    });
    assert!(playing.is_some(), "{:?}", events.of(&key));

    let announces = announces(&receiver);
    let last = announces.last().expect("an ANNOUNCE");
    let (wrapped, iv) = key_lines(last);
    let challenge = last.headers.get("Apple-Challenge").expect("a challenge");
    assert_eq!((wrapped.len(), iv.len(), challenge.len()), (342, 22, 22));
    assert_eq!(unpadded(challenge).len(), 16);
    let aes_key: [u8; 16] = key_pair()
        .oaep_decrypt::<Sha1>(&unpadded(wrapped))
        .expect("wrapped for this key pair")
        .try_into()
        .expect("16 bytes");
    let aes_iv: [u8; 16] = unpadded(iv).try_into().expect("16 bytes");
    let heard = wait_until(LONG, || {
        receiver
            .log()
            .audio
            .iter()
            .any(|packet| is_host_audio(&decrypted(aes_key, aes_iv, &packet.payload)))
    });
    assert!(heard, "the host's audio, once decrypted");

    let seen = events.of(&key);
    let lines = traces(&seen);
    let traced: Vec<bool> = lines
        .iter()
        .filter(|line| line.starts_with("ANNOUNCE request: "))
        .map(|line| {
            assert!(
                line.ends_with("], plain form") || line.ends_with("], encrypted form"),
                "{line}"
            );
            line.ends_with("], encrypted form")
        })
        .collect();
    let sent: Vec<bool> = announces.iter().map(has_key).collect();
    assert_eq!(traced, sent, "{lines:#?}");
    for hidden in [wrapped, iv, challenge] {
        assert!(!lines.iter().any(|line| line.contains(hidden)));
    }
    announces
}

// The refused connects in between leave the next try to the encrypted form.
// covers: P59
#[test]
fn a_speaker_that_dies_on_an_announce_without_a_key_plays_with_one() {
    let announces = plays_with_a_key(
        Behavior {
            away_after: Some((1, AWAY)),
            ..Behavior::default()
        },
        None,
    );
    let keys: Vec<bool> = announces.iter().map(has_key).collect();
    assert_eq!(keys, [false, true]);
}

// covers: P59
#[test]
fn a_challenged_announce_with_a_key_goes_again_whole() {
    let gate = PasswordGate {
        from_request: 1,
        ..PasswordGate::new("hunter2")
    };
    let announces = plays_with_a_key(
        Behavior {
            gate: Some(gate),
            ..Behavior::default()
        },
        Some("hunter2"),
    );
    let [_, challenged, again] = &announces[..] else {
        panic!("{} ANNOUNCEs", announces.len());
    };
    assert!(again.headers.get("Authorization").is_some());
    assert_eq!(challenged.body, again.body);
    assert_eq!(
        challenged.headers.get("Apple-Challenge"),
        again.headers.get("Apple-Challenge")
    );
}

/// Which of the first `count` ANNOUNCEs to a speaker that dies on `dies_on`
/// carried a key.
fn keys_sent(dies_on: DiesOn, count: usize) -> Vec<bool> {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(dies_on),
        ..Behavior::default()
    });
    let (sender, _host) = start_with_a_key(false);
    sender.add_speaker(
        receiver.device(1, &txt("cn=0,1", "et=0,1")),
        SpeakerOptions::new(Volume::Db(-20.0)),
    );
    first_keys(&receiver, count)
}

fn first_keys(receiver: &NetReceiver, count: usize) -> Vec<bool> {
    wait_until(LONG, || announces(receiver).len() >= count);
    announces(receiver)
        .iter()
        .take(count)
        .map(has_key)
        .collect()
}

// covers: P59
#[test]
fn a_speaker_that_answers_an_announce_without_a_key_and_then_dies_never_gets_one() {
    assert_eq!(keys_sent(DiesOn::PlainAnnounceAnswered, 4), [false; 4]);
}

// covers: P59
#[test]
fn a_speaker_that_dies_on_every_announce_gets_the_two_forms_in_turn() {
    assert_eq!(
        keys_sent(DiesOn::Announce, 5),
        [false, true, false, true, false]
    );
}

// It answers the ANNOUNCE with a key, so only its RECORD may settle the form.
// covers: P59
#[test]
fn a_speaker_that_closed_one_announce_while_it_restarted_plays_without_a_key_again() {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(DiesOn::KeyAfterRestart),
        ..Behavior::default()
    });
    let (sender, _host) = start_with_a_key(false);
    let device = receiver.device(1, &txt("cn=0,1", "et=0,1"));
    let key = device.key.clone();
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    let mut events = Events::default();
    let playing = events.wait_state(&sender, &key, 1, LONG, |state| {
        *state == SpeakerState::Playing
    });
    assert!(playing.is_some(), "{:?}", events.of(&key));
    assert_eq!(first_keys(&receiver, 3), [false, true, false]);
}

// covers: P59, P2
#[test]
fn a_refused_announce_with_a_key_does_not_move_a_speaker_to_airplay_2() {
    let receiver = NetReceiver::start(Behavior {
        dies_on: Some(DiesOn::PlainAnnounce),
        status: [("ANNOUNCE".to_owned(), 500)].into(),
        ..Behavior::default()
    });
    let (sender, _host) = start_with_a_key(true);
    let raop = receiver.record(1, &txt("cn=0,1", "et=0,1"));
    let id = receiver.device(1, &[]).key;
    let airplay = ServiceRecord {
        kind: ServiceKind::AirPlay,
        // Bits 38 and 48: AirPlay 2 capable (P16).
        txt: vec![
            b"features=0x0,0x10040".to_vec(),
            b"deviceid=02:00:5E:00:53:01".to_vec(),
        ],
        ..raop.clone()
    };
    let device = Device::from_records(id, Some(&raop), Some(&airplay)).expect("a device");
    assert!(device.verdict.airplay2);
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    assert_eq!(first_keys(&receiver, 3), [false, true, false]);
    assert_eq!(receiver.log().count("GET /info"), 0);
}
