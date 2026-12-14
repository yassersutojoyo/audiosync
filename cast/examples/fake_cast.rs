//! The tests' fake Cast device as a program, for checking a real AudioSync
//! against it by hand:
//! `cargo run --example fake_cast -- [<listen address>] [--port <n>] [--rate <r>]`
//! (127.0.0.1, port 8009 and rate 1.0 by default), then add the address in
//! the app by hand. It plays and reads the stream at `rate` times real time,
//! its position telling the truth, and prints one line per event. Commands,
//! one per line on stdin: `takeover` (another sender takes the device),
//! `drop` (the connection breaks; the device accepts the reconnect), `log`
//! (message types received so far) or `quit`.
//! On Windows it refuses to start: a listener there raises a Firewall
//! prompt, so it runs inside WSL on the WSL address instead.

#[path = "../tests/common/mod.rs"]
mod common;

use std::io::BufRead;
use std::net::{IpAddr, SocketAddr};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::{Behavior, Command, FakeDevice};

const USAGE: &str = "usage: fake_cast [<listen address>] [--port <n>] [--rate <fraction>]";
const WAV_BYTES_PER_SECOND: f64 = 192_000.0;

fn main() {
    if cfg!(windows) {
        eprintln!("fake_cast runs inside WSL only");
        std::process::exit(2);
    }
    let Some((address, rate)) = options(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let device = FakeDevice::start_on(Behavior::default(), address);
    println!("listening on {} rate {rate}", device.address);
    watch(&device, rate);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match line.trim() {
            "takeover" => device.send(Command::TakeOver),
            "drop" => device.send(Command::DropConnection),
            "log" => println!("{:?} fetches {}", device.types(), device.fetches().len()),
            "quit" => break,
            other => println!("unknown command: {other}"),
        }
    }
    device.join();
}

fn options(mut args: impl Iterator<Item = String>) -> Option<(SocketAddr, f64)> {
    let mut host = IpAddr::from([127, 0, 0, 1]);
    let mut port = 8009;
    let mut rate = 1.0;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => port = args.next()?.parse().ok()?,
            "--rate" => rate = args.next()?.parse().ok().filter(|r: &f64| *r > 0.0)?,
            _ => host = arg.parse().ok()?,
        }
    }
    Some((SocketAddr::new(host, port), rate))
}

/// Prints each message the sender sends, heartbeats left out, and once a
/// second the stream bytes read so far. The rate goes to the device with
/// the first connection, since a command sent before one is dropped.
fn watch(device: &FakeDevice, rate: f64) {
    let log = std::sync::Arc::clone(&device.log);
    let fetches = std::sync::Arc::clone(&device.fetches);
    let connections = std::sync::Arc::clone(&device.connections);
    let commands: mpsc::Sender<Command> = device.commands();
    thread::spawn(move || {
        let (mut seen, mut rate_sent, mut tick) = (0, false, 0u32);
        let mut reads: Vec<(usize, bool)> = Vec::new();
        loop {
            thread::sleep(Duration::from_millis(100));
            if !rate_sent && *connections.lock().expect("connections") > 0 {
                rate_sent = commands.send(Command::PlayAt(rate)).is_ok();
            }
            let messages: Vec<_> = log.lock().expect("log")[seen..].to_vec();
            seen += messages.len();
            for message in messages {
                let payload: serde_json::Value = message
                    .payload_utf8
                    .as_deref()
                    .and_then(|text| serde_json::from_str(text).ok())
                    .unwrap_or_default();
                let kind = payload["type"].as_str().unwrap_or("binary");
                if kind == "PING" || kind == "PONG" {
                    continue;
                }
                let url = payload["media"]["contentId"].as_str().unwrap_or("");
                println!("received {} {kind} {url}", message.namespace);
            }
            tick += 1;
            let fetches = fetches.lock().expect("fetches");
            for (index, fetch) in fetches.iter().enumerate() {
                if reads.len() <= index {
                    if fetch.head.is_empty() && !fetch.ended {
                        break;
                    }
                    let status = fetch.head.lines().next().unwrap_or("");
                    println!("fetch {index} started {status}");
                    reads.push((0, false));
                }
                let (shown, ended) = &mut reads[index];
                if (tick % 10 == 0 && fetch.received != *shown) || (fetch.ended && !*ended) {
                    *shown = fetch.received;
                    *ended = fetch.ended;
                    let seconds = fetch.received as f64 / WAV_BYTES_PER_SECOND;
                    let state = if fetch.ended { "ended" } else { "reading" };
                    println!("fetch {index} {state} {shown} bytes ({seconds:.1} s of WAV)");
                }
            }
        }
    });
}
