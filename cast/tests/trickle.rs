//! A device that sends bytes slowly but steadily, each inside the read
//! timeout, must not hold a read past its overall bound: one TLS record a
//! byte at a time could otherwise keep a check or a session in a single
//! read for minutes, the speaker silent and a deselect unanswered.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use audiosync_cast::client::CastClient;
use audiosync_cast::discovery::reach::{CONNECT_TIMEOUT, connects};
use audiosync_cast::ids::RequestIds;
use common::{Behavior, server_config};
use rustls::ServerConnection;

// covers: C18
#[test]
fn a_reach_handshake_trickled_a_byte_at_a_time_ends_within_a_few_connect_timeouts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let server_done = Arc::clone(&done);
    thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(500))).ok();
        let mut hello = [0u8; 4096];
        let _ = peer.read(&mut hello);
        // A handshake record header announcing 16 KiB, then its body a byte
        // at a time, each well inside the check's read timeout.
        if peer.write_all(&[0x16, 0x03, 0x03, 0x40, 0x00]).is_err() {
            return;
        }
        let until = Instant::now() + Duration::from_secs(30);
        while !server_done.load(Ordering::SeqCst) && Instant::now() < until {
            if peer.write_all(&[0x02]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
    });

    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(connects(address));
    });
    let bound = CONNECT_TIMEOUT * 4;
    let answer = receiver.recv_timeout(bound);
    done.store(true, Ordering::SeqCst);
    assert!(
        answer.is_ok(),
        "the reachability check was still in its handshake after {bound:?}"
    );
    assert_eq!(answer, Ok(false));
}

/// Connects to a device that completes the handshake and then sends one
/// 8 KiB record a byte at a time when `trickle` is set, nothing otherwise;
/// clears `selected` once the handshake is done and returns whether the
/// connect ended within 5 s of that.
fn deselect_ends_the_connect(trickle: bool) -> bool {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let handshaken = Arc::new(AtomicBool::new(false));
    let (server_done, server_handshaken) = (Arc::clone(&done), Arc::clone(&handshaken));
    let config = server_config(&Behavior::default()).0;
    thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_nodelay(true).ok();
        let mut tls = ServerConnection::new(config).expect("server");
        while tls.is_handshaking() {
            if tls.complete_io(&mut peer).is_err() {
                return;
            }
        }
        let mut record = Vec::new();
        if trickle {
            tls.writer().write_all(&[0u8; 8192]).unwrap();
            while tls.wants_write() {
                tls.write_tls(&mut record).unwrap();
            }
        }
        server_handshaken.store(true, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(40);
        let mut bytes = record.into_iter();
        while !server_done.load(Ordering::SeqCst) && Instant::now() < until {
            if let Some(byte) = bytes.next()
                && peer.write_all(&[byte]).is_err()
            {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });

    let selected = Arc::new(AtomicBool::new(true));
    let connecting = Arc::clone(&selected);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result =
            CastClient::connect_while(&[address], RequestIds::starting_at(1), &connecting, None);
        let _ = sender.send(result.is_ok());
    });

    let start = Instant::now();
    while !handshaken.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        handshaken.load(Ordering::SeqCst),
        "the handshake never finished"
    );
    thread::sleep(Duration::from_millis(500));
    selected.store(false, Ordering::SeqCst);
    let answer = receiver.recv_timeout(Duration::from_secs(5));
    done.store(true, Ordering::SeqCst);
    answer.is_ok()
}

// covers: C88
#[test]
fn a_record_trickled_a_byte_at_a_time_does_not_hold_a_deselect() {
    assert!(
        deselect_ends_the_connect(true),
        "the connect was still inside one read 5 s after the deselect"
    );
}

/// The control: a device silent after the handshake lets the deselect
/// through, so a red above is the trickle's doing.
#[test]
fn a_device_silent_after_the_handshake_lets_a_deselect_through() {
    assert!(deselect_ends_the_connect(false));
}
