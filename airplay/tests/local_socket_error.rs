//! A socket error of the sender's own side on the RTSP connection is no
//! close by the receiver (P249): the speaker is retried on P142's schedule,
//! with no evidence window. The error is made by closing the sender's own
//! socket handles behind the reader's back, so its next receive fails with
//! WSAENOTSOCK, which no peer can cause. Windows only (the handle walk).
#![cfg(windows)]

mod common;

use std::collections::BTreeSet;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::{FromRawSocket, IntoRawSocket, RawSocket};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use audiosync_airplay::discovery::{Device, DeviceId, DeviceKey};
use audiosync_airplay::sender::{Sender, SenderConfig, SpeakerEvent, SpeakerOptions, SpeakerState};
use audiosync_airplay::takeover::TakeoverReport;
use audiosync_airplay::volume::Volume;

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

unsafe extern "system" {
    fn GetHandleInformation(handle: *mut std::ffi::c_void, flags: *mut u32) -> i32;
}

/// The handle values this process has open. Asks the handle table only,
/// so a handle in the middle of a read answers at once.
fn open_handles() -> BTreeSet<u64> {
    (4..0x1_0000u64)
        .step_by(4)
        .filter(|&handle| {
            let mut flags = 0;
            // SAFETY: a value that is no handle only fails the call.
            unsafe { GetHandleInformation(handle as *mut _, &mut flags) != 0 }
        })
        .collect()
}

/// Closes every socket handle opened since `before` and connected to
/// `peer`; returns how many it found (the reader and the writer hold one
/// each). Asking an older pipe handle for a peer while another thread
/// reads it waits for that read, which held CI for an hour.
fn close_handles_to(peer: SocketAddr, before: &BTreeSet<u64>) -> usize {
    let mut found = 0;
    for &handle in open_handles().difference(before) {
        // SAFETY: the handle is only asked for its peer; a value that is no
        // socket answers with an error and is handed back unclosed.
        let stream = unsafe { TcpStream::from_raw_socket(handle as RawSocket) };
        if stream.peer_addr().ok() == Some(peer) {
            drop(stream);
            found += 1;
        } else {
            let _ = stream.into_raw_socket();
        }
    }
    found
}

// covers: P249
#[test]
fn a_local_socket_error_is_not_a_close_by_the_receiver() {
    let _serial = serial();
    let receiver = NetReceiver::start(Behavior::default());
    let config = SenderConfig {
        evidence_window: Some(Duration::from_secs(10)),
        ..SenderConfig::default()
    };
    let (sender, writer) = Sender::start(config).expect("the sender starts");
    let _host = HostAudio::start(writer);
    let mut events = Events::default();
    let key = DeviceKey::Id(DeviceId([0x02, 0x00, 0x5E, 0x00, 0x53, 1]));
    let device: Device = receiver.device(1, PCM_TXT);
    let before = open_handles();
    sender.add_speaker(device, SpeakerOptions::new(Volume::Db(-20.0)));
    assert!(
        events
            .wait_state(&sender, &key, 1, LONG, |s| *s == SpeakerState::Playing)
            .is_some(),
        "{:?}",
        events.of(&key)
    );
    let seen = events.of(&key).len();

    assert!(
        close_handles_to(receiver.address, &before) > 0,
        "the sender's RTSP socket is found"
    );
    // P142's first retry comes 1 s after the loss; the window would hold it
    // for 10 s.
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        thread::sleep(Duration::from_millis(50));
        events.drain(&sender);
    }
    let after: Vec<SpeakerEvent> = events.of(&key).into_iter().skip(seen).collect();
    // The sender still owns the handle values just closed; its own close
    // of them could hit a newer socket, so the process ends without it.
    std::mem::forget(sender);
    assert!(
        !after.is_empty(),
        "the sender noticed nothing of the error within 5 s"
    );
    let takeovers: Vec<&TakeoverReport> = after
        .iter()
        .filter_map(|event| match event {
            SpeakerEvent::Takeover(report) => Some(report),
            _ => None,
        })
        .collect();
    assert!(
        takeovers.is_empty(),
        "the receiver closed nothing, yet the sender reports {takeovers:?}: {after:?}"
    );
}

/// The control: a receive on a handle closed behind its owner fails with
/// an error of our own side, not an end of stream or a reset.
// Serial: a socket the test above opens meanwhile could take the closed
// handle value, and the peek would wait on it; the thread bounds that wait.
#[test]
fn a_receive_on_a_handle_closed_behind_it_fails_with_a_local_error() {
    let _serial = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let before = open_handles();
    let ours = TcpStream::connect(listener.local_addr().expect("address")).expect("connects");
    let (_theirs, _) = listener.accept().expect("accepts");
    assert_eq!(
        close_handles_to(ours.peer_addr().expect("peer"), &before),
        1
    );
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(ours.peek(&mut [0u8; 16]).map_err(|e| e.raw_os_error()));
        std::mem::forget(ours);
    });
    let peeked = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the peek returns");
    const WSAENOTSOCK: i32 = 10038;
    assert_eq!(peeked, Err(Some(WSAENOTSOCK)));
}

/// Asking a pipe handle for its peer while another thread reads it waits
/// for that read, as a handle of the CI runner kept the walk waiting for
/// an hour: the walk leaves handles older than its snapshot alone.
#[test]
fn the_handle_walk_never_waits_on_a_handle_held_in_a_read() {
    let _serial = serial();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let (mut reader, writer) = std::io::pipe().expect("a pipe");
    thread::spawn(move || {
        let _ = reader.read(&mut [0u8; 1]);
    });
    thread::sleep(Duration::from_millis(200));
    let before = open_handles();
    let (done, walked) = mpsc::channel();
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let _ = done.send(close_handles_to(address, &before));
    });
    let found = walked.recv_timeout(Duration::from_secs(10));
    drop(writer);
    assert_eq!(found, Ok(0), "the walk waited on the pipe's read");
}
