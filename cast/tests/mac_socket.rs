//! Measures how much stream audio the sockets hold once a device stops
//! reading, one line per repeat. It checks nothing; this branch never merges.

#![cfg(unix)]

#[allow(dead_code)]
#[path = "common/http.rs"]
mod http;

use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicI16, Ordering};
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use audiosync_cast::audio::{StreamFormat, audio_ring};
use audiosync_cast::stream::{PROBE, SendSide, StreamConfig, StreamServer, socket_option};

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const BLOCK: usize = 960 * 4;
/// What the red test skips before it looks for the oldest audio.
const TEST_LIMIT: usize = 2 * (48_000 * 4 / 5) + 2 * 8 * 1024 + 2 * BLOCK;
const SO_NREAD: libc::c_int = 0x1020;
const SO_NWRITE: libc::c_int = 0x1024;

struct Case {
    name: &'static str,
    side: SendSide,
    receive: Option<usize>,
    /// Frames the queue drops before the device reads again.
    dropped: u64,
    repeats: usize,
}

const fn case(name: &'static str, side: SendSide, receive: Option<usize>) -> Case {
    Case {
        name,
        side,
        receive,
        dropped: 48_000,
        repeats: 5,
    }
}

const SMALL: Option<usize> = Some(8 * 1024);

const CASES: [Case; 10] = [
    case("shipped, 8K receive", SendSide::Shipped, SMALL),
    case("shipped, default receive", SendSide::Shipped, None),
    case("send alone, 8K receive", SendSide::Alone, SMALL),
    case("send alone, default receive", SendSide::Alone, None),
    case("half, 8K receive", SendSide::Half, SMALL),
    case("1448-byte segments, 8K receive", SendSide::Segments, SMALL),
    case("listener, 8K receive", SendSide::Listener, SMALL),
    case("notsent lowat, 8K receive", SendSide::NotSent, SMALL),
    case("nwrite gate, 8K receive", SendSide::Gate, SMALL),
    Case {
        name: "shipped, 8K receive, 7 s stall",
        side: SendSide::Shipped,
        receive: SMALL,
        dropped: 240_000,
        repeats: 2,
    },
];

fn show(value: Option<usize>) -> String {
    value.map_or_else(|| "n/a".to_owned(), |value| value.to_string())
}

fn age(resumed: i16, audio: &[u8]) -> i32 {
    let samples = audio.as_chunks::<2>().0.iter();
    let oldest = samples
        .map(|pair| i16::from_le_bytes(*pair))
        .filter(|&number| number != 0)
        .min()
        .expect("audio");
    (i32::from(resumed) - i32::from(oldest)) * 10
}

fn measure(case: &Case, repeat: usize) {
    PROBE.lock().unwrap_or_else(PoisonError::into_inner).side = case.side;
    let (writer, reader) = audio_ring(48_000);
    let config = StreamConfig {
        local_ip: LOCAL,
        allowed: vec![LOCAL],
        format: StreamFormat::wav(48_000).expect("rate"),
    };
    let server = StreamServer::start(config, reader).expect("starts");
    // Each 10 ms of audio is its own number, so a block tells its age.
    let stop = Arc::new(AtomicBool::new(false));
    let newest = Arc::new(AtomicI16::new(0));
    let (stopped, number) = (Arc::clone(&stop), Arc::clone(&newest));
    let feeder = thread::spawn(move || {
        let start = Instant::now();
        while !stopped.load(Ordering::SeqCst) {
            let next = number.fetch_add(1, Ordering::SeqCst) + 1;
            writer.write_i16(&[next; 960]);
            let due = start + Duration::from_millis(10) * u32::from(next.unsigned_abs());
            thread::sleep(due.saturating_duration_since(Instant::now()));
        }
    });

    let (address, path) = http::split_url(&server.url()).expect("url");
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None);
    let socket = socket.expect("socket");
    if let Some(receive) = case.receive {
        socket.set_recv_buffer_size(receive).expect("buffer");
    }
    let receive_set = socket_option(&socket, libc::SO_RCVBUF);
    socket.connect(&address.into()).expect("connects");
    let mut stream = TcpStream::from(socket);
    let receive_connected = socket_option(&stream, libc::SO_RCVBUF);
    let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
    stream.write_all(request.as_bytes()).expect("asks");
    let (head, mut body) = http::read_response(&mut stream, Duration::ZERO);
    assert_eq!(http::status(&head), 200);

    let read = body.len() & !1;
    let stalled = Instant::now();
    let (mut peak, mut peak_at) = (0, 0);
    loop {
        let stats = server.stats();
        let swallowed = (stats.frames_sent as usize * 4).saturating_sub(read);
        if swallowed > peak {
            peak = swallowed;
            peak_at = stalled.elapsed().as_millis();
        }
        if stats.queue_frames_dropped >= case.dropped {
            break;
        }
        assert!(stalled.elapsed() < Duration::from_secs(40), "{stats:?}");
        thread::sleep(Duration::from_millis(5));
    }
    let (calls, send_held, send_buffer) = {
        let mut probe = PROBE.lock().unwrap_or_else(PoisonError::into_inner);
        let socket = probe.socket.take().expect("the server's socket");
        (
            std::mem::take(&mut probe.calls),
            socket_option(&socket, SO_NWRITE),
            socket_option(&socket, libc::SO_SNDBUF),
        )
    };
    let receive_held = socket_option(&stream, SO_NREAD);
    let receive_buffer = socket_option(&stream, libc::SO_RCVBUF);

    let resumed = newest.load(Ordering::SeqCst);
    let reading = Instant::now();
    let mut buffer = [0; 8192];
    while body.len() < read + peak.max(TEST_LIMIT) + 10 * BLOCK {
        assert!(reading.elapsed() < Duration::from_secs(40), "reads");
        if let Ok(count) = http::read_timed(&mut stream, &mut buffer) {
            body.extend_from_slice(&buffer[..count]);
        }
    }
    let audio = http::chunks(&body)[1..].concat();
    println!(
        "PROBE {}, repeat {repeat}: peak {peak} bytes = {} ms, last grew at {peak_at} ms; \
         send side {}, receive side {}; age {} ms past {TEST_LIMIT}, {} ms past the peak, \
         {} ms at once; {calls}, at the end {}; rcvbuf {} set, {} connected, {} at the end",
        case.name,
        peak / 192,
        show(send_held),
        show(receive_held),
        age(resumed, &audio[read + TEST_LIMIT..]),
        age(resumed, &audio[read + peak..]),
        age(resumed, &audio[read..]),
        show(send_buffer),
        show(receive_set),
        show(receive_connected),
        show(receive_buffer),
    );
    stop.store(true, Ordering::SeqCst);
    feeder.join().expect("feeder");
    drop(stream);
    server.stop();
}

#[test]
fn what_the_sockets_hold() {
    for case in &CASES {
        for repeat in 1..=case.repeats {
            if catch_unwind(AssertUnwindSafe(|| measure(case, repeat))).is_err() {
                println!("PROBE {}, repeat {repeat}: no result", case.name);
            }
        }
    }
}
