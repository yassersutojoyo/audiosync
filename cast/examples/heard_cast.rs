//! A stand-in Cast TV for the network proof
//! (scripts/stranger/network_proof.py): the tests' fake device on every
//! address of its network namespace at port 8009, whose records avahi
//! publishes. For each tenth of a second of the stream it reads in real time
//! it prints `heard <unix ms> <peak of the PCM, 0 to 1> <volume, 0 to 1>`.
//! Commands, one per line on stdin: `moved` (its address changed under a
//! playing app: the connections of the old one are dead and the player gave
//! up on the stream) and `off` (switched off: no app runs when it is back).
//! It keeps its volume through both.
//! On Windows it refuses to start: a listener there raises a Firewall prompt.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::BufRead;
use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Behavior, Command, FakeDevice};
use serde_json::{Value, json};

const LEVEL: f64 = 0.3;

/// The PCM of one fetch: the chunk framing and the WAV header taken off.
#[derive(Default)]
struct Samples {
    framed: Vec<u8>,
    audio: Vec<u8>,
    past_header: bool,
}

impl Samples {
    fn push(&mut self, bytes: &[u8]) {
        self.framed.extend_from_slice(bytes);
        while let Some(line) = self.framed.windows(2).position(|pair| pair == b"\r\n") {
            let size = std::str::from_utf8(&self.framed[..line])
                .ok()
                .and_then(|text| usize::from_str_radix(text.trim(), 16).ok())
                .unwrap_or(0);
            let end = line + 2 + size;
            if self.framed.len() < end + 2 {
                break;
            }
            self.audio.extend_from_slice(&self.framed[line + 2..end]);
            self.framed.drain(..end + 2);
        }
        if !self.past_header
            && let Some(name) = self.audio.windows(4).position(|name| name == b"data")
            && self.audio.len() >= name + 8
        {
            self.audio.drain(..name + 8);
            self.past_header = true;
        }
    }

    /// The highest sample since the last call.
    fn take_peak(&mut self) -> Option<f64> {
        if !self.past_header {
            return None;
        }
        let samples = self.audio.as_chunks::<2>().0;
        let whole = samples.len() * 2;
        let peak = (samples.iter())
            .map(|sample| i16::from_le_bytes(*sample).unsigned_abs())
            .max();
        self.audio.drain(..whole);
        peak.map(|peak| f64::from(peak) / 32_768.0)
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis())
}

fn main() {
    if cfg!(windows) {
        eprintln!("heard_cast runs on Linux only");
        std::process::exit(2);
    }
    let mut behavior = Behavior::default();
    behavior.volume["level"] = json!(LEVEL);
    let device = FakeDevice::start_on(behavior, SocketAddr::from(([0, 0, 0, 0], 8009)));
    println!("listening on {}", device.address);

    let commands = device.commands();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let app = match line.trim() {
                "moved" => Command::AppMedia(None),
                "off" => Command::ClearApps,
                other => {
                    eprintln!("unknown command: {other}");
                    continue;
                }
            };
            let _ = commands.send(app);
            let _ = commands.send(Command::DropConnection);
        }
    });

    let (mut level, mut muted) = (LEVEL, false);
    let (mut messages, mut fetched) = (0, 0);
    let mut real_time = false;
    let mut samples = Samples::default();
    loop {
        thread::sleep(Duration::from_millis(100));
        // A command sent before the first connection is dropped.
        if !real_time && device.connection_count() > 0 {
            device.send(Command::PlayAt(1.0));
            real_time = true;
        }
        {
            let log = device.log.lock().expect("log");
            for message in &log[messages..] {
                let payload: Value = (message.payload_utf8.as_deref())
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or_default();
                let kind = payload["type"].as_str().unwrap_or("binary");
                if !matches!(kind, "PING" | "PONG" | "GET_STATUS") {
                    println!("message {} {kind} {}", unix_ms(), payload["volume"]);
                }
                if kind == "SET_VOLUME" {
                    level = payload["volume"]["level"].as_f64().unwrap_or(level);
                    muted = payload["volume"]["muted"].as_bool().unwrap_or(muted);
                }
            }
            messages = log.len();
        }
        let (count, bytes) = {
            let mut fetches = device.fetches.lock().expect("fetches");
            let count = fetches.len();
            let latest = fetches.last_mut().filter(|fetch| !fetch.head.is_empty());
            let bytes = latest.map_or_else(Vec::new, |fetch| std::mem::take(&mut fetch.body));
            (count, bytes)
        };
        if count != fetched {
            fetched = count;
            samples = Samples::default();
            println!("fetch {} {count}", unix_ms());
        }
        samples.push(&bytes);
        if let Some(peak) = samples.take_peak() {
            let volume = if muted { 0.0 } else { level };
            println!("heard {} {peak:.5} {volume}", unix_ms());
        }
    }
}
