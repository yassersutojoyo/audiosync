//! A stand-in Cast TV for the proof of a TV that is away for a minute
//! (scripts/stranger/tv_back_proof.py): the tests' fake device at port 8009
//! of the address it is given, in a network namespace or a container of its
//! own. For each tenth of a second of the stream it reads in real time it
//! prints `heard <unix ms> <peak of the PCM, 0 to 1> <volume, 0 to 1>`; also
//! `connected`, `message` and `fetch`, with the time.
//! Commands, one per line on stdin: `announce` and `quiet` (its mDNS records
//! are sent, or end with no goodbye), and for its return `free` (no app runs)
//! and `app` (another one does), which also end its connections. `film` (another
//! app opens), `input` (another input shows, with the sender's app still open)
//! and `home` (no app runs) happen in front of a sender, which reads them in
//! the status. Whoever does the first two turns it up; otherwise it keeps its
//! volume. `mistake` is one status that says another input shows, untrue.
//! On Windows it starts only on a CI runner, in a container: elsewhere a
//! listener raises a Firewall prompt.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::BufRead;
use std::net::{IpAddr, SocketAddr};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use audiosync_cast::message::{DEFAULT_MEDIA_RECEIVER, NS_RECEIVER, PLATFORM};
use common::{Behavior, Command, FakeDevice, app, json_message, tv_app};
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde_json::{Value, json};

const LEVEL: f64 = 0.3;
const FILM_LEVEL: f64 = 0.9;
const PORT: u16 = 8009;
const HOST_LABEL: &str = "rig-tv";
const TXT: &[(&str, &str)] = &[
    ("id", "5e7f80b123f2a8c41d27e4b8f9a06c1d"),
    ("fn", "Rig TV"),
    ("md", "Chromecast"),
    ("ve", "05"),
    ("ca", "4101"),
    ("st", "0"),
];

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

/// Sends the TV's records until it is killed: a process of its own, since a
/// daemon that is shut down says goodbye.
fn send_records(ip: &str) -> ! {
    let daemon = ServiceDaemon::new().expect("mDNS");
    let info = ServiceInfo::new(
        "_googlecast._tcp.local.",
        "Rig-TV",
        &format!("{HOST_LABEL}.local."),
        ip,
        PORT,
        TXT,
    )
    .expect("the record");
    daemon.register(info).expect("registered");
    loop {
        thread::park();
    }
}

struct Records {
    ip: String,
    sender: Option<Child>,
}

impl Records {
    fn quiet(&mut self) {
        if let Some(mut sender) = self.sender.take() {
            let _ = sender.kill();
            let _ = sender.wait();
        }
    }

    fn announce(&mut self) {
        self.quiet();
        let program = std::env::current_exe().expect("this program");
        let sender = std::process::Command::new(program)
            .args(["records", &self.ip])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("the records' process");
        self.sender = Some(sender);
    }
}

fn main() {
    if cfg!(windows) && std::env::var_os("GITHUB_ACTIONS").is_none() {
        eprintln!("heard_cast runs on Linux, or in a CI runner's Windows container");
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [records, ip] = args.as_slice()
        && records == "records"
    {
        send_records(ip);
    }
    let ip: IpAddr = (args.first())
        .and_then(|ip| ip.parse().ok())
        .expect("usage: heard_cast <address>");
    let mut behavior = Behavior::default();
    behavior.volume["level"] = json!(LEVEL);
    let device = FakeDevice::start_on(behavior, SocketAddr::new(ip, PORT));
    println!("listening on {}", device.address);
    let mut records = Records {
        ip: ip.to_string(),
        sender: None,
    };

    let (tell, told) = mpsc::channel();
    thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            let _ = tell.send(line.trim().to_owned());
        }
    });

    let (mut level, mut muted) = (LEVEL, false);
    let (mut messages, mut fetched, mut connected) = (0, 0, 0);
    // The fetches before its last return, whose late bytes no app plays.
    let mut over = 0;
    let mut real_time = false;
    let mut samples = Samples::default();
    loop {
        thread::sleep(Duration::from_millis(100));
        // A command sent before the first connection is dropped.
        if !real_time && device.connection_count() > 0 {
            device.send(Command::PlayAt(1.0));
            real_time = true;
        }
        loop {
            let line = match told.try_recv() {
                Ok(line) => line,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    records.quiet();
                    return;
                }
            };
            println!("told {} {line}", unix_ms());
            match line.as_str() {
                "announce" => records.announce(),
                "quiet" => records.quiet(),
                "free" | "app" => {
                    over = device.fetches.lock().expect("fetches").len();
                    device.send(if line == "free" {
                        Command::ClearApps
                    } else {
                        Command::SetApps(vec![tv_app("RIG0TVAPP")])
                    });
                    device.send(Command::DropConnection);
                }
                "film" | "input" | "home" => {
                    over = device.fetches.lock().expect("fetches").len();
                    device.send(Command::SetFlags(Some(json!(line != "input")), None));
                    if line != "home" {
                        level = FILM_LEVEL;
                        device.send(Command::SetVolume(level, muted));
                    }
                    match line.as_str() {
                        "film" => device.send(Command::SetApps(vec![tv_app("RIG0TVAPP")])),
                        "home" => device.send(Command::ClearApps),
                        _ => {}
                    }
                    device.send(Command::Broadcast);
                }
                "mistake" => {
                    let ours = app(DEFAULT_MEDIA_RECEIVER, "session-1", "transport-1");
                    let status = json!({
                        "type": "RECEIVER_STATUS",
                        "requestId": 0,
                        "status": {
                            "applications": [ours],
                            "isActiveInput": false,
                            "volume": {"level": level, "muted": muted},
                        },
                    });
                    let status = json_message(PLATFORM, "*", NS_RECEIVER, status);
                    device.send(Command::Send(status));
                }
                other => eprintln!("unknown command: {other}"),
            }
        }
        if device.connection_count() != connected {
            connected = device.connection_count();
            println!("connected {} {connected}", unix_ms());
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
        if count <= over {
            continue;
        }
        samples.push(&bytes);
        if let Some(peak) = samples.take_peak() {
            let volume = if muted { 0.0 } else { level };
            println!("heard {} {peak:.5} {volume}", unix_ms());
        }
    }
}
