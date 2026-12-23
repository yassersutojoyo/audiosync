//! A stand-in Cast TV for the update proof
//! (.github/workflows/update-levels.yml): the tests' fake device on one
//! address (the first argument) at port 8009, advertised over mDNS under a
//! name (the second). For each tenth of a second of the stream it reads in
//! real time it prints
//! `heard <unix ms> <peak of the PCM, 0 to 1> <volume, 0 to 1>`.
//! On Windows it runs on a CI runner only: a listener raises a Firewall
//! prompt. Development only; examples never enter a release build.

#[path = "../tests/common/mod.rs"]
mod common;

use std::net::{IpAddr, SocketAddr};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Behavior, Command, FakeDevice};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde_json::{Value, json};

const LEVEL: f64 = 0.3;
const HOST_LABEL: &str = "stranger-tv";
const ID: &str = "5e7f80b123f2a8c41d27e4b8f9a06c1d";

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

fn advertise(ip: IpAddr, port: u16, name: &str) -> Result<ServiceDaemon, mdns_sd::Error> {
    let daemon = ServiceDaemon::new()?;
    let txt: &[(&str, &str)] = &[
        ("id", ID),
        ("fn", name),
        ("md", "Chromecast"),
        ("ve", "05"),
        ("ca", "4101"),
        ("st", "0"),
    ];
    let info = ServiceInfo::new(
        "_googlecast._tcp.local.",
        &format!("Chromecast-{ID}"),
        &format!("{HOST_LABEL}.local."),
        ip.to_string().as_str(),
        port,
        txt,
    )?;
    daemon.register(info)?;
    Ok(daemon)
}

fn main() {
    if cfg!(windows) && std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("heard_cast runs on Linux and CI runners only");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(ip) = args.first().and_then(|text| text.parse::<IpAddr>().ok()) else {
        eprintln!("usage: heard_cast <address> [<name>]");
        std::process::exit(2);
    };
    let name = args.get(1).map_or("Stranger TV", String::as_str);
    let mut behavior = Behavior::default();
    behavior.volume["level"] = json!(LEVEL);
    let device = FakeDevice::start_on(behavior, SocketAddr::from((ip, 8009)));
    let _daemon = advertise(ip, device.address.port(), name).unwrap_or_else(|error| {
        eprintln!("heard_cast: mDNS: {error}");
        std::process::exit(1);
    });
    println!("listening on {}", device.address);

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
