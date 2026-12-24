//! A stand-in AirPlay 1 receiver for .github/workflows/output-latency.yml:
//! the tests' fake receiver ([`NetReceiver`]) on one address, advertised over
//! mDNS as a PCM-only speaker, that tells when it plays each burst of the
//! rig's train instead of playing it. The time is the one the sender's sync
//! packets give the burst's first loud frame, plus the latency the receiver
//! reports (engine spec S283, as in `stranger_rx`), taken onto this machine's
//! performance counter through the shortest timing exchange of the session.
//! Windows only; examples never enter a release build.
//!
//! ```text
//! latency_rx <address> <name> <number>
//! ```
//!
//! Prints `onset <performance counter, 100 ns> <round trip, us>` per burst.
//! A datagram to UDP port 7999 is answered with the counter, so the rig can
//! check that both sides of the container read the same one.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::Write;
use std::net::{IpAddr, UdpSocket};
use std::time::{Duration, Instant};

use audiosync_airplay::audio::{FRAMES_PER_PACKET, read_pcm_payload};
use audiosync_airplay::clock::SenderClock;
use common::FakeReceiver;
use common::net::{Behavior, Log, NetReceiver};
use mdns_sd::{ServiceDaemon, ServiceInfo};

const RATE: f64 = 44_100.0;
const CLOCK_PORT: u16 = 7999;
/// 0.15 of full scale, as output_latency.py has it: 30% of a burst's peak.
const LOUD: u16 = 4_915;
/// A burst starts after this many frames under [`LOUD`], 200 ms.
const QUIET: u32 = 8_820;
const PCM_TXT: &[(&str, &str)] = &[
    ("txtvers", "1"),
    ("ch", "2"),
    ("cn", "0"),
    ("et", "0"),
    ("sr", "44100"),
    ("ss", "16"),
    ("tp", "UDP"),
    ("md", "0,1,2"),
];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
}

/// The performance counter in 100 ns, as WASAPI stamps its packets.
fn counter() -> i64 {
    let (mut count, mut frequency) = (0i64, 1i64);
    // SAFETY: both write one i64 through a pointer to a local.
    unsafe {
        QueryPerformanceCounter(&raw mut count);
        QueryPerformanceFrequency(&raw mut frequency);
    }
    (i128::from(count) * 10_000_000 / i128::from(frequency)) as i64
}

/// One instant on both clocks: the tightest of many readings.
fn tie() -> (Instant, i64) {
    (0..1_000)
        .map(|_| {
            let (before, at, after) = (counter(), Instant::now(), counter());
            (after - before, at, (before + after) / 2)
        })
        .min_by_key(|(width, _, _)| *width)
        .map(|(_, at, count)| (at, count))
        .expect("a thousand readings")
}

/// A burst's first loud frame, in the session `ssrc`, whose first packet came at `began`.
struct Onset {
    rtp: u32,
    came: Instant,
    began: Instant,
}

/// When the sender says `onset` is heard, and the round trip that ties the clocks.
fn heard_at(log: &Log, clock: &SenderClock, onset: &Onset) -> Option<(Instant, Duration)> {
    let from = onset.began.checked_sub(Duration::from_secs(1))?;
    let (_, _, sync) = log
        .syncs
        .iter()
        .filter(|(at, _, _)| *at >= from)
        .min_by_key(|(at, _, _)| {
            at.saturating_duration_since(onset.came) + onset.came.saturating_duration_since(*at)
        })?;
    let timing = log
        .timing
        .iter()
        .filter(|timing| timing.sent_at >= from)
        .min_by_key(|timing| timing.replied_at - timing.sent_at)?;
    let trip = timing.replied_at - timing.sent_at;
    let heard = clock.seconds_of(sync.time)
        + f64::from(onset.rtp.wrapping_sub(sync.rtp_heard) as i32) / RATE;
    let after = heard - clock.seconds_of(timing.reply.transmit);
    let at = timing.sent_at + trip / 2;
    let span = Duration::from_secs_f64(after.abs());
    let at = if after >= 0.0 {
        at + span
    } else {
        at.checked_sub(span)?
    };
    Some((at, trip))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [ip, name, number] = args.as_slice() else {
        eprintln!("usage: latency_rx <address> <name> <number>");
        std::process::exit(2);
    };
    let ip: IpAddr = ip.parse().expect("an address");
    let number: u8 = number.parse().expect("a number");
    let reported = FakeReceiver::new().audio_latency.unwrap_or(0);
    let added = Duration::from_secs_f64(f64::from(reported) / RATE);
    let receiver = NetReceiver::start_at(ip, Behavior::default()).expect("the receiver's ports");
    let daemon = ServiceDaemon::new().expect("mDNS");
    daemon
        .register(
            ServiceInfo::new(
                "_raop._tcp.local.",
                &format!("02005E0053{number:02X}@{name}"),
                &format!("latency-rx-{number}.local."),
                ip.to_string().as_str(),
                receiver.address.port(),
                PCM_TXT,
            )
            .expect("a service"),
        )
        .expect("the advertisement");
    let socket = UdpSocket::bind((ip, CLOCK_PORT)).expect("the clock port");
    std::thread::spawn(move || {
        let mut asked = [0u8; 16];
        while let Ok((_, from)) = socket.recv_from(&mut asked) {
            let _ = socket.send_to(counter().to_string().as_bytes(), from);
        }
    });

    let (tied, count) = tie();
    println!(
        "ready reports={reported} adds_ms={:.1}",
        added.as_secs_f64() * 1e3
    );
    let clock = SenderClock::new(Instant::now());
    let mut frames = vec![[0i16; 2]; FRAMES_PER_PACKET];
    let mut read = 0;
    let mut session: Option<(u32, Instant)> = None;
    let mut loud: Option<u32> = None;
    let mut waiting: Vec<Onset> = Vec::new();
    loop {
        {
            let log = receiver.log();
            for packet in &log.audio[read..] {
                let (ssrc, start) = (packet.header.ssrc, packet.header.timestamp);
                if session.is_none_or(|(known, _)| known != ssrc) {
                    session = Some((ssrc, packet.at));
                    loud = None;
                }
                let count = (packet.payload.len() / 4).min(FRAMES_PER_PACKET);
                read_pcm_payload(&packet.payload, &mut frames[..count]);
                for (index, frame) in frames[..count].iter().enumerate() {
                    if frame[0].unsigned_abs() < LOUD {
                        continue;
                    }
                    let rtp = start.wrapping_add(index as u32);
                    let since = loud.map_or(QUIET + 1, |last| rtp.wrapping_sub(last));
                    // A resent packet lies before the last loud frame.
                    if since < u32::MAX / 2 {
                        if since > QUIET {
                            waiting.push(Onset {
                                rtp,
                                came: packet.at,
                                began: session.map_or(packet.at, |(_, began)| began),
                            });
                        }
                        loud = Some(rtp);
                    }
                }
            }
            read = log.audio.len();
            // A second on, the syncs around the packet are in.
            waiting.retain(|onset| {
                if onset.came.elapsed() < Duration::from_secs(1) {
                    return true;
                }
                match heard_at(&log, &clock, onset) {
                    Some((at, trip)) => {
                        let at = at + added;
                        let after = at.saturating_duration_since(tied).as_nanos() as i64;
                        println!("onset {} {}", count + after / 100, trip.as_micros());
                    }
                    None => println!("untimed"),
                }
                false
            });
        }
        if std::io::stdout().flush().is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
