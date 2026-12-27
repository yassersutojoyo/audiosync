//! The source changed from the whole system to one app while a slow output
//! plays, with the real backend: `slow_sink.c` records what reaches the
//! output, `heard.py` says what is in the recording.

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use audiosync_core::ring::Ring;

use super::{Player, detached, node_id, output, produce, run, wait, wait_until_in};
use crate::audio::SESSION_RATE;
use crate::audio::backend::{AudioBackend, SourceId};
use crate::audio::controller::RendererHandle;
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

/// What a pick in the system's sound settings writes.
fn pick_default(name: &str) {
    let value = format!("{{\"name\":\"{name}\"}}");
    let key = "default.configured.audio.sink";
    run("pw-metadata", &["0", key, &value, "Spa:String:JSON"]);
}

fn now_ns() -> u64 {
    timing::monotonic_hns() * 100
}

/// The app's window: a poll every half second, and 50 ms after the outputs
/// change where the version follows them.
struct Window {
    next_poll: Instant,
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
                let _ = backend.poll();
                self.next_poll += Duration::from_millis(500);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The default output and who plays into the slow one, each time it changes.
fn watch(app: u32, other: u32, stop: &AtomicBool) -> (String, Vec<(u64, String)>) {
    let registry = Registry::start().unwrap();
    let own = std::process::id();
    let mut lines = String::new();
    let mut defaults: Vec<(u64, String)> = Vec::new();
    let mut last = String::new();
    while !stop.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(10));
        let (Ok(graph), Ok(processes)) = (registry.graph(), procfs::snapshot()) else {
            continue;
        };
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
            defaults.push((now_ns(), default));
            last = line;
        }
    }
    (lines, defaults)
}

fn scene(latency_ms: u64, pick: Option<u64>, dir: &Path, unmet: &mut Vec<String>) {
    let name = pick.map_or_else(
        || format!("{latency_ms}-none"),
        |pick| format!("{latency_ms}-{pick}"),
    );
    let bluetooth = latency_ms >= 50;
    let raw = dir.join(format!("{name}.f32"));
    let sink = Sink(
        Command::new(std::env::var("AS_SINK").unwrap())
            .args([SLOW, &(latency_ms * 1_000_000).to_string()])
            .arg(&raw)
            .arg(if bluetooth { "1" } else { "0" })
            .spawn()
            .unwrap(),
    );
    wait();
    wait();
    run("wpctl", &["set-volume", &node_id(SLOW).to_string(), "1"]);
    let first = if pick.is_some() { "as-a" } else { SLOW };
    pick_default(first);
    wait();
    let mut marks = String::new();

    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (stop, thread) = produce(ring.writer().unwrap(), |_| 0.0);
    let mut probe = output(&ring, SLOW, 4800, 1.0);
    std::thread::sleep(Duration::from_millis(2500));
    let (used, rejected, timing) = probe.reported_latency_ns();
    let asked = Instant::now();
    probe.request_stop();
    while !probe.is_faded() && asked.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let faded = asked.elapsed();
    drop(probe);
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap();
    let _ = writeln!(
        marks,
        "LATENCY reported={latency_ms} read_ms={} turned_down={rejected:?} timing={timing:?} \
         bluetooth={bluetooth} faded_after_ms={}",
        used / 1_000_000,
        faded.as_millis()
    );
    if !(latency_ms..latency_ms + 100).contains(&(used / 1_000_000)) {
        unmet.push(format!("{name}: the app read {used} ns"));
    }

    let play = |file: &str| {
        let path = std::env::var(file).unwrap();
        Player(detached(&format!("pw-play --latency 1024 {path}")))
    };
    let app = play("AS_APP");
    let other = play("AS_OTHER");
    for player in [&app, &other] {
        if let Err(failure) = wait_until_in(player.0, first) {
            unmet.push(format!("{name}: {failure}"));
        }
    }
    let watched = Arc::new(AtomicBool::new(false));
    let watcher = std::thread::spawn({
        let (stop, app, other) = (Arc::clone(&watched), app.0, other.0);
        move || watch(app, other, &stop)
    });

    let mut backend = crate::audio::pipewire::open().unwrap();
    backend.set_debug_log(DebugLog::new(Some(dir.join(format!("{name}.log")))));
    backend.hold_out_default_sink();
    let endpoints = backend.driver_default_endpoints().expect("the own seam");
    backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
    backend.list_outputs().unwrap();
    backend.set_output_volume(SLOW, 50.0);
    backend.set_output_enabled(SLOW, true).unwrap();
    backend.start(&SourceId::WholeSystem).unwrap();
    let mut window = Window {
        next_poll: Instant::now() + Duration::from_millis(500),
        follow: None,
    };
    window.pass(&mut backend, Instant::now() + Duration::from_secs(5));

    let ahead = Duration::from_millis(pick.unwrap_or(0));
    let change = Instant::now() + ahead + Duration::from_millis(1600);
    // The next poll comes 100 ms after the change.
    window.next_poll = change + Duration::from_millis(100);
    while window.next_poll > Instant::now() + Duration::from_millis(500) {
        window.next_poll -= Duration::from_millis(500);
    }
    window.pass(&mut backend, change - ahead);
    let picked = now_ns();
    let picker = pick.map(|_| {
        let _ = writeln!(marks, "PICK {picked}");
        std::thread::spawn(|| pick_default(SLOW))
    });
    window.pass(&mut backend, change);
    let changed = now_ns();
    let _ = writeln!(marks, "CHANGE {changed}");
    if let Err(error) = backend.start(&SourceId::App { root_pid: app.0 }) {
        unmet.push(format!("{name}: the source didn't change: {error}"));
    }
    window.pass(&mut backend, Instant::now() + Duration::from_secs(5));
    let _ = writeln!(marks, "END {}", now_ns());
    if !matches!(backend.running_source(), Some(SourceId::App { root_pid }) if root_pid == app.0) {
        unmet.push(format!("{name}: plays {:?}", backend.running_source()));
    }
    for player in [&app, &other] {
        if !Path::new(&format!("/proc/{}", player.0)).exists() {
            unmet.push(format!("{name}: player {} is gone", player.0));
        }
    }
    if let Some(picker) = picker {
        picker.join().unwrap();
    }
    watched.store(true, Ordering::Release);
    let (lines, defaults) = watcher.join().unwrap();
    marks.push_str(&lines);
    let took = defaults
        .iter()
        .find(|(at, default)| *at >= picked && default == SLOW)
        .map(|(at, _)| (at - picked) / 1_000_000);
    if let Some(pick) = pick {
        let _ = writeln!(marks, "TOOK {took:?} ms after the pick");
        if took.is_none_or(|ms| ms > pick + 500) {
            unmet.push(format!(
                "{name}: his pick became the default after {took:?} ms"
            ));
        }
    }
    backend.stop();
    window.pass(&mut backend, Instant::now() + Duration::from_millis(1500));
    drop(backend);
    drop((app, other));
    drop(sink);
    std::fs::write(dir.join(format!("{name}.marks")), &marks).unwrap();
    println!("{name}\n{marks}");
}

#[test]
#[ignore = "needs a PipeWire daemon, the sink as-a and slow_sink"]
fn the_source_changes_while_a_slow_output_plays() {
    crate::audio::pipewire::on_outputs_changed(|| WOKEN.store(true, Ordering::Release)); // HEAD ONLY
    let dir = std::path::PathBuf::from(std::env::var("AS_OUT").unwrap());
    let mut unmet = Vec::new();
    for latency_ms in [20, 250] {
        for pick in [None, Some(5000), Some(300), Some(50)] {
            scene(latency_ms, pick, &dir, &mut unmet);
        }
    }
    assert!(unmet.is_empty(), "{unmet:#?}");
}
