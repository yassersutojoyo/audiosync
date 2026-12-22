//! A stand-in AirPlay 1 receiver for the network proof
//! (scripts/stranger/network_proof.py): the tests' fake receiver
//! ([`NetReceiver`]) on every address of its network namespace, whose
//! records avahi publishes. It prints `port <n>` and then, for each tenth of
//! a second it plays, `heard <unix ms> <peak of the PCM, 0 to 1> <volume in
//! dB>`; audio that comes over 200 ms after its time is dropped, as a
//! receiver does. Development only; examples never enter a release build.

#[path = "../tests/common/mod.rs"]
mod common;

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use audiosync_airplay::audio::{FRAMES_PER_PACKET, read_pcm_payload};
use audiosync_airplay::clock::SenderClock;
use audiosync_airplay::rtsp::{Method, Request};
use common::net::{Behavior, NetReceiver};

const RATE: f64 = 44_100.0;
const LATE: Duration = Duration::from_millis(200);
const WINDOW: Duration = Duration::from_millis(100);

/// Where the sender's clock stands against this process's.
struct Mapping {
    /// The sender-clock seconds of a timing reply and the local instant it
    /// was taken at (the exchange's midpoint).
    sender_s: f64,
    at: Instant,
    /// The RTP timestamp heard at `heard_s` sender-clock seconds.
    rtp: u32,
    heard_s: f64,
}

impl Mapping {
    fn play_at(&self, rtp: u32) -> Instant {
        let sender = self.heard_s + f64::from(rtp.wrapping_sub(self.rtp) as i32) / RATE;
        let after = sender - self.sender_s;
        let span = Duration::from_secs_f64(after.abs());
        if after >= 0.0 {
            self.at + span
        } else {
            self.at.checked_sub(span).unwrap_or(self.at)
        }
    }
}

fn volume_of(request: &Request) -> Option<f64> {
    if request.method != Method::SetParameter {
        return None;
    }
    let body = std::str::from_utf8(&request.body).ok()?;
    body.trim().strip_prefix("volume:")?.trim().parse().ok()
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis())
}

fn main() {
    let any = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let receiver = NetReceiver::start_at(any, Behavior::default()).unwrap_or_else(|error| {
        eprintln!("heard_rx: can't listen: {error}");
        std::process::exit(1);
    });
    println!("port {}", receiver.address.port());

    let clock = SenderClock::new(Instant::now());
    let mut volume = 0.0;
    let mut session: Option<Instant> = None;
    let mut pending: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    let mut frames = vec![[0i16; 2]; FRAMES_PER_PACKET];
    let mut window = Instant::now();
    let mut peak: Option<u16> = None;
    loop {
        let mapping = {
            let mut log = receiver.log();
            for (at, request) in log.requests.drain(..) {
                if request.method == Method::Setup {
                    session = Some(at);
                    pending.clear();
                }
                if let Some(set) = volume_of(&request) {
                    volume = set;
                    receiver.behavior().volume_answer = Some(format!("volume: {set:.6}\r\n"));
                    println!("volume {} {volume}", unix_ms());
                }
            }
            for packet in log.audio.drain(..) {
                if session.is_some_and(|began| packet.at >= began) {
                    pending.insert(packet.header.timestamp, packet.payload);
                }
            }
            let sync = log
                .syncs
                .last()
                .filter(|sync| session.is_some_and(|began| sync.0 >= began));
            match (log.timing.last(), sync) {
                (Some(timing), Some((_, _, sync))) => Some(Mapping {
                    sender_s: clock.seconds_of(timing.reply.transmit),
                    at: timing.sent_at + (timing.replied_at - timing.sent_at) / 2,
                    rtp: sync.rtp_heard,
                    heard_s: clock.seconds_of(sync.time),
                }),
                _ => None,
            }
        };
        if let Some(mapping) = mapping {
            let now = Instant::now();
            pending.retain(|&rtp, payload| {
                let due = mapping.play_at(rtp);
                if due > now {
                    return true;
                }
                if due + LATE >= now {
                    let count = (payload.len() / 4).min(FRAMES_PER_PACKET);
                    read_pcm_payload(payload, &mut frames[..count]);
                    let loudest = (frames[..count].iter().flatten())
                        .map(|sample| sample.unsigned_abs())
                        .max();
                    peak = peak.max(loudest);
                }
                false
            });
        }
        if window.elapsed() >= WINDOW {
            window = Instant::now();
            if let Some(loudest) = peak.take() {
                let share = f64::from(loudest) / 32_768.0;
                println!("heard {} {share:.5} {volume}", unix_ms());
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
