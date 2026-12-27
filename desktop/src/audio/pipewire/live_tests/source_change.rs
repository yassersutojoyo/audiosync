//! One take of the source changed from the whole system to one app with no
//! other output picked and no default ever set, with the real backend:
//! `slow_sink.c` is the output and records what reaches it, `twice.py` says how
//! long the app was heard twice.

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use audiosync_core::ring::Ring;

use super::{Player, detached, landed, node_id, output, produce, run, wait, wait_until_in};
use crate::audio::SESSION_RATE;
use crate::audio::backend::{AudioBackend, SourceId};
use crate::audio::default_output::tests::{Calls, Store};
use crate::audio::pipewire::driver::PipeWireBackend;
use crate::audio::pipewire::registry::Registry;
use crate::audio::pipewire::{procfs, timing};
use crate::debug_log::DebugLog;

const SLOW: &str = "as-bt";
const LEAVING_RETRY: Duration = Duration::from_millis(20); // HEAD ONLY
static WOKEN: AtomicBool = AtomicBool::new(false);

struct Sink(Child);

impl Drop for Sink {
    fn drop(&mut self) {
        run("kill", &[&self.0.id().to_string()]);
        let _ = self.0.wait();
    }
}

/// The default the user set, as the daemon holds it, and the one the session
/// manager remembers; empty without one.
fn stored_default() -> String {
    let held = run("pw-metadata", &["0", "default.configured.audio.sink"]);
    let held = held.lines().filter(|line| line.contains("value:"));
    let state = std::env::var("XDG_STATE_HOME").unwrap();
    let state = std::fs::read_to_string(format!("{state}/wireplumber/default-nodes"));
    let state = state.unwrap_or_default();
    let remembered = state.lines().filter(|line| line.contains("audio.sink"));
    held.chain(remembered).collect::<Vec<_>>().join(" / ")
}

fn now_ns() -> u64 {
    timing::monotonic_hns() * 100
}

/// The app's window: a poll every half second, and 50 ms after the outputs
/// change where the version follows them.
struct Window {
    next_poll: Instant,
    polls: Vec<(u64, u64)>,
    follow: Option<Instant>,
}

impl Window {
    fn pass(&mut self, backend: &mut PipeWireBackend, until: Instant) {
        while Instant::now() < until {
            if WOKEN.swap(false, Ordering::AcqRel) && self.follow.is_none() {
                self.follow = Some(Instant::now() + Duration::from_millis(50));
            }
            if self.follow.is_some_and(|at| Instant::now() >= at) {
                self.follow = None;
                let again = backend.follow_outputs(); // HEAD ONLY
                self.follow = again.then(|| Instant::now() + LEAVING_RETRY); // HEAD ONLY
            }
            if Instant::now() >= self.next_poll {
                let start = now_ns();
                let _ = backend.poll();
                self.polls.push((start, now_ns()));
                self.next_poll += Duration::from_millis(500);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The default output and who plays into the slow one, each time it changes.
fn watch(app: u32, other: u32, ready: &AtomicBool, stop: &AtomicBool) -> String {
    let registry = Registry::start().unwrap();
    let processes = procfs::snapshot().unwrap();
    let own = std::process::id();
    let mut lines = String::new();
    let mut last = String::new();
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(1));
        let Ok(graph) = registry.graph() else {
            continue;
        };
        ready.store(true, Ordering::Release);
        let slow = graph.named(SLOW).map(|(id, _)| id);
        let plays = |pid: u32| {
            graph.links.values().any(|link| {
                Some(link.input_node) == slow
                    && graph.owner_pid(link.output_node, &processes) == Some(pid)
            })
        };
        let default = graph.default_sink.clone().unwrap_or_default();
        let line = format!(
            "default={default} app={} other={} copy={}",
            plays(app),
            plays(other),
            plays(own)
        );
        if line != last {
            let _ = writeln!(lines, "LINKS {} {line}", now_ns());
            last = line;
        }
    }
    lines
}

/// What the app reads of the output's delay, in ms.
fn read_latency() -> u64 {
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (stop, thread) = produce(ring.writer().unwrap(), |_| 0.0);
    let probe = output(&ring, SLOW, 4800, 1.0);
    std::thread::sleep(Duration::from_millis(1500));
    let (used, _, _) = probe.reported_latency_ns();
    drop(probe);
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap();
    used / 1_000_000
}

#[test]
#[ignore = "needs a PipeWire daemon and slow_sink"]
fn one_take_of_the_source_changed_with_no_pick() {
    crate::audio::pipewire::on_outputs_changed(|| WOKEN.store(true, Ordering::Release)); // HEAD ONLY
    let var = |name: &str| std::env::var(name).unwrap();
    let take = var("AS_TAKE");
    let latency_ms: u64 = var("AS_LATENCY").parse().unwrap();
    let phase_ms: u64 = var("AS_PHASE").parse().unwrap();
    let mut marks = String::new();

    let sink = Sink(
        Command::new(var("AS_SINK"))
            .args([SLOW, &(latency_ms * 1_000_000).to_string()])
            .arg(format!("{take}.f32"))
            .arg(if latency_ms >= 50 { "1" } else { "0" })
            .arg("stream")
            .spawn()
            .unwrap(),
    );
    wait();
    run("wpctl", &["set-volume", &node_id(SLOW).to_string(), "1"]);
    let read_ms = read_latency();
    let _ = writeln!(marks, "LATENCY {latency_ms} read {read_ms}");
    if !(latency_ms + 1..latency_ms + 60).contains(&read_ms) {
        let _ = writeln!(marks, "UNMET the app read {read_ms} ms of delay");
    }

    let play = |file: &str| {
        let path = var(file);
        Player(detached(&format!("pw-play --latency 1024 {path}")))
    };
    let app = play("AS_APP");
    let other = play("AS_OTHER");
    for player in [&app, &other] {
        if let Err(failure) = wait_until_in(player.0, SLOW) {
            let _ = writeln!(marks, "UNMET {failure}");
        }
    }
    let (ready, stop) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let watcher = std::thread::spawn({
        let (ready, stop) = (Arc::clone(&ready), Arc::clone(&stop));
        let (app, other) = (app.0, other.0);
        move || watch(app, other, &ready, &stop)
    });
    while !ready.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(600));

    let stored = stored_default();
    if !stored.is_empty() {
        let _ = writeln!(marks, "UNMET a default is stored before: {stored}");
    }
    for player in [&app, &other] {
        let (default, sinks) = landed(player.0);
        if default.as_deref() != Some(SLOW) || sinks.iter().any(|sink| sink != SLOW) {
            let _ = writeln!(marks, "UNMET before: default {default:?}, in {sinks:?}");
        }
    }
    let _ = writeln!(marks, "START {}", now_ns());
    let mut backend = crate::audio::pipewire::open().unwrap();
    backend.set_debug_log(DebugLog::new(Some(format!("{take}.log").into())));
    backend.hold_out_default_sink();
    let endpoints = backend.driver_default_endpoints().expect("the own seam");
    backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
    backend.list_outputs().unwrap();
    backend.set_output_volume(SLOW, 70.0);
    backend.set_output_enabled(SLOW, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    let mut window = Window {
        next_poll: Instant::now() + Duration::from_millis(500),
        polls: Vec::new(),
        follow: None,
    };
    // The change falls at a different point between two polls in each take.
    window.pass(
        &mut backend,
        Instant::now() + Duration::from_millis(3500 + phase_ms),
    );
    let epoch = SystemTime::UNIX_EPOCH;
    let wall = SystemTime::now().duration_since(epoch).unwrap().as_nanos();
    let _ = writeln!(marks, "CLOCK {} {wall}", now_ns());
    let _ = writeln!(marks, "CHANGE {}", now_ns());
    let source = SourceId::App { root_pid: app.0 };
    if let Err(error) = backend.start(&source) {
        let _ = writeln!(marks, "UNMET the source didn't change: {error}");
    }
    window.polls.clear();
    window.pass(&mut backend, Instant::now() + Duration::from_secs(5));
    let _ = writeln!(marks, "END {}", now_ns());
    let (default, mut sinks) = landed(app.0);
    sinks.dedup();
    let _ = writeln!(marks, "LANDED {} default={default:?}", sinks.join(","));
    let _ = writeln!(marks, "STORED {}", stored_default());
    for (start, end) in &window.polls {
        let _ = writeln!(marks, "POLL {start} {end}");
    }
    if !matches!(backend.running_source(), Some(SourceId::App { root_pid }) if root_pid == app.0) {
        let _ = writeln!(marks, "UNMET it plays {:?}", backend.running_source());
    }
    for player in [&app, &other] {
        if !Path::new(&format!("/proc/{}", player.0)).exists() {
            let _ = writeln!(marks, "UNMET player {} is gone", player.0);
        }
    }
    stop.store(true, Ordering::Release);
    marks.push_str(&watcher.join().unwrap());
    backend.stop();
    window.pass(&mut backend, Instant::now() + Duration::from_millis(1000));
    drop(backend);
    drop((app, other));
    drop(sink);
    std::fs::write(format!("{take}.marks"), &marks).unwrap();
}
