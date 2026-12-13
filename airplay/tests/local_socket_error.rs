//! A socket error of the sender's own side on the RTSP connection is no
//! close by the receiver (P249): the speaker is retried on P142's schedule,
//! with no evidence window. The error is made by closing the sender's own
//! socket handles behind the reader's back, so its next receive fails with
//! WSAENOTSOCK, which no peer can cause. Windows only (the handle walk).
#![cfg(windows)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::os::windows::io::{AsRawSocket, FromRawSocket, IntoRawSocket, RawSocket};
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

type Handle = *mut std::ffi::c_void;

unsafe extern "system" {
    fn GetHandleInformation(handle: Handle, flags: *mut u32) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn DuplicateHandle(
        source_process: Handle,
        source: Handle,
        target_process: Handle,
        target: *mut Handle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn CompareObjectHandles(first: Handle, second: Handle) -> i32;
}

/// The handle values this process has open. Asks the handle table only,
/// so a handle in the middle of a read answers at once.
fn open_handles() -> BTreeSet<u64> {
    (4..0x1_0000u64)
        .step_by(4)
        .filter(|&handle| {
            let mut flags = 0;
            // SAFETY: a value that is no handle only fails the call.
            unsafe { GetHandleInformation(handle as Handle, &mut flags) != 0 }
        })
        .collect()
}

/// The handles open at one moment, each with a duplicate of its own, so a
/// value closed and reused since then is told apart from the old handle.
struct Snapshot(BTreeMap<u64, usize>);

impl Snapshot {
    fn take() -> Self {
        let mut held = BTreeMap::new();
        for handle in open_handles() {
            let mut duplicate = std::ptr::null_mut();
            // SAFETY: duplicating asks the handle table only. A handle that
            // cannot be duplicated is kept as old (0), so it is never walked.
            let ok = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    handle as Handle,
                    GetCurrentProcess(),
                    &mut duplicate,
                    0,
                    0,
                    2, // DUPLICATE_SAME_ACCESS
                ) != 0
            };
            held.insert(handle, if ok { duplicate as usize } else { 0 });
        }
        Snapshot(held)
    }

    /// Whether `handle` is still the object it was when the snapshot was
    /// taken, or one of the snapshot's own duplicates.
    fn holds(&self, handle: u64) -> bool {
        if self.0.values().any(|&d| d as u64 == handle) {
            return true;
        }
        self.0.get(&handle).is_some_and(|&duplicate| {
            if duplicate == 0 {
                return true;
            }
            // SAFETY: both are handles of this process; comparing does no I/O.
            unsafe { CompareObjectHandles(duplicate as Handle, handle as Handle) != 0 }
        })
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        for &duplicate in self.0.values().filter(|&&d| d != 0) {
            // SAFETY: each duplicate is owned by the snapshot alone.
            unsafe { CloseHandle(duplicate as Handle) };
        }
    }
}

/// Closes every socket handle opened since `before` and connected to
/// `peer`; returns how many it found (the reader and the writer hold one
/// each). Asking an older pipe handle for a peer while another thread
/// reads it waits for that read, which held CI for an hour.
fn close_handles_to(peer: SocketAddr, before: &Snapshot) -> usize {
    let mut found = 0;
    for handle in open_handles().into_iter().filter(|&h| !before.holds(h)) {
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
    // Handles other threads close meanwhile give their values to the
    // sender's new sockets, as in the control test below.
    let freed_meanwhile: Vec<_> = (0..256).map(|_| std::io::pipe().expect("a pipe")).collect();
    let before = Snapshot::take();
    drop(freed_meanwhile);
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
    // Another thread may close a handle meanwhile (libtest's handle of the
    // test before, a leaked sender), and Windows gives its value to `ours`.
    let freed_meanwhile = std::io::pipe().expect("a pipe");
    drop(freed_meanwhile);
    let ours = TcpStream::connect(listener.local_addr().expect("address")).expect("connects");
    let (_theirs, _) = listener.accept().expect("accepts");
    // The test owns `ours`, so it closes that handle by value: a snapshot
    // walk would take a reused value for an old handle.
    // SAFETY: `ours` is forgotten after the peek, so it is closed only here.
    drop(unsafe { TcpStream::from_raw_socket(ours.as_raw_socket()) });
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
    let before = Snapshot::take();
    let (done, walked) = mpsc::channel();
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let _ = done.send(close_handles_to(address, &before));
    });
    let found = walked.recv_timeout(Duration::from_secs(10));
    drop(writer);
    assert_eq!(found, Ok(0), "the walk waited on the pipe's read");
}
