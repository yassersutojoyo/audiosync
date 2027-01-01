//! Tests against a running PipeWire daemon, ignored by default: the Linux CI
//! job starts one with WirePlumber and two null sinks, `as-a` (the default)
//! and `as-b`, and runs them with `cargo test -- --ignored`. What reaches a
//! sink is recorded by `pw-record`, linked by hand to the sinks' monitors:
//! `as-a` on the left channel, `as-b` on the right, one clock for both.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audiosync_core::eq::equalizer;
use audiosync_core::reader::Reader;
use audiosync_core::render::RendererControl;
use audiosync_core::ring::{Ring, RingWriter};
use audiosync_core::volume::SharedGain;

use super::registry::{self, Registry};
use super::{graph, microphone, playback, stream};
use crate::audio::SESSION_RATE;
use crate::audio::calibration::Microphone;
use crate::audio::capture::Feeds;
use crate::audio::controller::{CaptureHandle, CaptureState, RendererHandle};
use crate::audio::default_output::{DefaultEndpoints, Role};
use crate::audio::routing::EndpointVolume;
use crate::debug_log::DebugLog;

mod receivers;

const RATE: usize = SESSION_RATE as usize;

fn run(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn wait() {
    std::thread::sleep(Duration::from_millis(1000));
}

fn node_id(name: &str) -> u64 {
    let objects: serde_json::Value = serde_json::from_str(&run("pw-dump", &[])).unwrap();
    objects
        .as_array()
        .unwrap()
        .iter()
        .find(|object| object["info"]["props"]["node.name"] == name)
        .and_then(|object| object["id"].as_u64())
        .unwrap_or_else(|| panic!("no node {name}"))
}

/// The streams and clients the daemon lists, with the process IDs they
/// name, for a failure message.
fn processes_listed() -> Vec<String> {
    let objects: serde_json::Value = serde_json::from_str(&run("pw-dump", &[])).unwrap();
    let keys = [
        "node.name",
        "media.class",
        "client.id",
        "pipewire.sec.pid",
        "application.process.id",
    ];
    objects
        .as_array()
        .unwrap()
        .iter()
        .filter(|object| {
            let props = &object["info"]["props"];
            props["pipewire.sec.pid"].is_number()
                || props["media.class"]
                    .as_str()
                    .is_some_and(|class| class.starts_with("Stream/"))
        })
        .map(|object| {
            let props = &object["info"]["props"];
            let named: Vec<String> = keys
                .iter()
                .filter(|key| !props[**key].is_null())
                .map(|key| format!("{key}={}", props[*key]))
                .collect();
            format!("{} {}", object["id"], named.join(" "))
        })
        .collect()
}

fn set_default(name: &str) {
    run("wpctl", &["set-default", &node_id(name).to_string()]);
    wait();
}

/// A 16-bit stereo WAV of `seconds` of a sine at `hz`, amplitude `level`.
fn tone(name: &str, hz: f64, level: f64, seconds: f64) -> PathBuf {
    let path = std::env::temp_dir().join(format!("audiosync-{name}.wav"));
    let frames = (seconds * RATE as f64) as u32;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + frames * 4).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend((RATE as u32).to_le_bytes());
    bytes.extend((RATE as u32 * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((frames * 4).to_le_bytes());
    for n in 0..frames {
        let phase = 2.0 * std::f64::consts::PI * hz * f64::from(n) / RATE as f64;
        let sample = (level * 32767.0 * phase.sin()) as i16;
        bytes.extend(sample.to_le_bytes());
        bytes.extend(sample.to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

/// Starts `command` in a shell that backgrounds it and exits, so the
/// process is no descendant of the test's; returns its PID.
fn detached(command: &str) -> u32 {
    let output = Command::new("sh")
        .args(["-c", &format!("{command} >/dev/null 2>&1 & echo $!")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap()
}

fn kill(pid: u32) {
    run("kill", &[&pid.to_string()]);
}

/// A `pw-record` of both sinks' monitors into a float WAV.
struct Recorder {
    child: Child,
    path: PathBuf,
}

impl Recorder {
    fn start(name: &str) -> Recorder {
        let path = std::env::temp_dir().join(format!("audiosync-rec-{name}.wav"));
        let node = format!("ci-rec-{name}");
        let child = Command::new("pw-record")
            .args([
                "--target",
                "0",
                "--rate",
                "48000",
                "--channels",
                "2",
                "--format",
                "f32",
                "-P",
                &format!("{{ node.name = {node} node.autoconnect = false }}"),
            ])
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait();
        for (sink, channel) in [("as-a", "FL"), ("as-b", "FR")] {
            run(
                "pw-link",
                &[
                    &format!("{sink}:monitor_FL"),
                    &format!("{node}:input_{channel}"),
                ],
            );
        }
        Recorder { child, path }
    }

    /// Stops the recording and gives its left and right channels.
    fn finish(mut self) -> (Vec<f32>, Vec<f32>) {
        run("kill", &["-INT", &self.child.id().to_string()]);
        let _ = self.child.wait();
        let (left, right) = read_float_wav(&self.path);
        (left, right)
    }
}

/// The two channels of a 32-bit float stereo WAV.
fn read_float_wav(path: &Path) -> (Vec<f32>, Vec<f32>) {
    let bytes = std::fs::read(path).unwrap();
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        if id == b"data" {
            let data = &bytes[at + 8..];
            let mut left = Vec::new();
            let mut right = Vec::new();
            for frame in data.as_chunks::<8>().0 {
                left.push(f32::from_le_bytes(frame[0..4].try_into().unwrap()));
                right.push(f32::from_le_bytes(frame[4..8].try_into().unwrap()));
            }
            return (left, right);
        }
        at += 8 + size + size % 2;
    }
    panic!("no data in {}", path.display());
}

/// Writes `signal` of each session frame into `writer` in real time until
/// stopped.
fn produce(
    mut writer: RingWriter,
    signal: impl Fn(usize) -> f32 + Send + 'static,
) -> (Arc<AtomicBool>, JoinHandle<()>) {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        let start = Instant::now();
        let mut written = 0;
        let mut block = Vec::with_capacity(960);
        while !thread_stop.load(Ordering::Relaxed) {
            let due = (start.elapsed().as_secs_f64() * RATE as f64) as usize;
            while written + 480 <= due {
                block.clear();
                for n in written..written + 480 {
                    let sample = signal(n);
                    block.extend([sample, sample]);
                }
                writer.write(&block, 480);
                written += 480;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    (stop, thread)
}

/// An output of the shared ring to `sink` at `delay_frames` and `gain`.
fn output(ring: &Arc<Ring>, sink: &str, delay_frames: i64, gain: f32) -> playback::Playback {
    let registry = Registry::start().unwrap();
    let target = playback::target(&registry.graph().unwrap(), sink).unwrap();
    let reader = Reader::new(Arc::clone(ring), SESSION_RATE);
    reader.control().set_delay_frames(delay_frames);
    let control = RendererControl::new(&reader);
    playback::start(target, reader, control, Arc::new(SharedGain::new(gain))).unwrap()
}

/// The frames where each burst starts: a sample above 0.1 after at least
/// 100 ms below it.
fn onsets(samples: &[f32]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut quiet = RATE;
    for (index, sample) in samples.iter().enumerate() {
        if sample.abs() > 0.1 {
            if quiet >= RATE / 10 {
                found.push(index);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    found
}

fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0, |peak, sample| peak.max(sample.abs()))
}

/// The power of `hz` in `samples`, by Goertzel.
fn power(samples: &[f32], hz: f64) -> f64 {
    let coefficient = 2.0 * (2.0 * std::f64::consts::PI * hz / RATE as f64).cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for &sample in samples {
        let s0 = f64::from(sample) + coefficient * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coefficient * s1 * s2
}

/// A burst of 5 ms every half second.
fn bursts(frame: usize) -> f32 {
    if frame % (RATE / 2) < RATE / 200 {
        0.5
    } else {
        0.0
    }
}

/// The median distance from each left onset to the right onset after it.
fn median_offset(left: &[f32], right: &[f32]) -> i64 {
    let right = onsets(right);
    let mut offsets: Vec<i64> = onsets(left)
        .into_iter()
        .filter_map(|at| {
            right
                .iter()
                .map(|&other| other as i64 - at as i64)
                .min_by_key(|offset| offset.abs())
        })
        .collect();
    assert!(offsets.len() >= 3, "too few bursts: {offsets:?}");
    offsets.sort_unstable();
    offsets[offsets.len() / 2]
}

/// How many frames further along the ring `b` anchored than `a` would have
/// in `b`'s cycle: the frames written between their anchors less the frames
/// due in the time between those cycles. A writer that falls behind and
/// catches up between the two anchors makes it nonzero, and `b` then plays
/// that much earlier. Also returns its uncertainty, the frames written while
/// either anchoring callback ran.
fn anchor_skew(a: &playback::Playback, b: &playback::Playback) -> (i64, i64) {
    let [a_before, a_after, a_ns] = a.anchor();
    let [b_before, b_after, b_ns] = b.anchor();
    assert!(a_ns > 0 && b_ns > 0, "an output never anchored");
    let due = ((b_ns - a_ns) as f64 * RATE as f64 / 1e9).round() as i64;
    (
        b_before - a_before - due,
        (a_after - a_before) + (b_after - b_before),
    )
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn outputs_follow_the_default_and_hotplug() {
    set_default("as-a");
    let registry = Registry::start().unwrap();
    let listing = registry.graph().unwrap().listing();
    let names: Vec<(&str, &str, bool)> = listing
        .endpoints
        .iter()
        .map(|e| (e.id.as_str(), e.name.as_str(), e.is_default))
        .collect();
    assert!(names.contains(&("as-a", "AudioSync A", true)), "{names:?}");
    assert!(names.contains(&("as-b", "AudioSync B", false)), "{names:?}");
    registry.take_outputs_changed();
    set_default("as-b");
    assert!(registry.take_outputs_changed());
    let graph = registry.graph().unwrap();
    let default: Vec<_> = graph
        .listing()
        .endpoints
        .into_iter()
        .filter(|e| e.is_default)
        .collect();
    assert_eq!(default[0].id, "as-b");
    set_default("as-a");
    registry.take_outputs_changed();
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            "{ factory.name=support.null-audio-sink node.name=as-c media.class=Audio/Sink object.linger=true audio.position=[FL FR] }",
        ],
    );
    wait();
    assert!(registry.take_outputs_changed());
    assert!(registry.graph().unwrap().named("as-c").is_some());
    run("pw-cli", &["destroy", &node_id("as-c").to_string()]);
    wait();
    assert!(registry.take_outputs_changed());
    assert!(registry.graph().unwrap().named("as-c").is_none());
}

// covers: S473
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_new_default_wakes_the_host_before_its_next_poll() {
    static WOKEN: AtomicBool = AtomicBool::new(false);
    set_default("as-a");
    registry::on_outputs_changed(|| WOKEN.store(true, Ordering::Release));
    let registry = Registry::start().unwrap();
    wait();
    registry.take_outputs_changed();
    WOKEN.store(false, Ordering::Release);
    let asked = Instant::now();
    run("wpctl", &["set-default", &node_id("as-b").to_string()]);
    while !WOKEN.load(Ordering::Acquire) && asked.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        WOKEN.load(Ordering::Acquire),
        "nothing told the host of the new default within 2 s"
    );
    assert_eq!(
        registry.graph().unwrap().default_sink.as_deref(),
        Some("as-b")
    );
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn the_own_sink_becomes_the_default_and_goes_with_the_connection() {
    set_default("as-a");
    let registry = Registry::start().unwrap();
    wait();
    let graph = registry.graph().unwrap();
    // A sink names the process that made it, so an effects app is known (S487).
    let (own_sink, _) = graph.named(graph::OWN_SINK).unwrap();
    let processes = super::procfs::snapshot().unwrap();
    assert_eq!(
        graph.owner_pid(own_sink, &processes),
        Some(std::process::id())
    );
    assert!(
        graph
            .listing()
            .endpoints
            .iter()
            .all(|e| e.id != graph::OWN_SINK)
    );
    let mut defaults = registry.sink_defaults(DebugLog::default());
    let candidates = defaults.endpoints().unwrap();
    assert_eq!(
        crate::audio::default_output::silent_endpoint(&candidates, &["as-a"]),
        Some(graph::OWN_SINK)
    );
    defaults
        .set_default(graph::OWN_SINK, Role::Console)
        .unwrap();
    wait();
    assert_eq!(
        defaults.default_id(Role::Console).unwrap().as_deref(),
        Some(graph::OWN_SINK)
    );
    // The session manager's choice, read from PipeWire itself: pactl may reach another server.
    let in_use = || run("pw-metadata", &["0", "default.audio.sink"]);
    assert!(in_use().contains(graph::OWN_SINK), "{}", in_use());
    defaults.set_default("as-a", Role::Multimedia).unwrap();
    wait();
    assert!(in_use().contains("\"as-a\""), "{}", in_use());
    drop(defaults);
    drop(registry);
    wait();
    assert!(!run("pw-cli", &["ls", "Node"]).contains(graph::OWN_SINK));
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn outputs_play_at_their_delay_and_gain() {
    set_default("as-a");
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (stop, producer) = produce(ring.writer().unwrap(), bursts);

    // Both stages run before any check, so a failure shows both offsets.
    let recorder = Recorder::start("gain");
    let a = output(&ring, "as-a", 0, 1.0);
    let b = output(&ring, "as-b", 0, 0.5);
    std::thread::sleep(Duration::from_secs(4));
    let running = !a.has_ended() && !b.has_ended();
    let latencies = [a.reported_latency_ns(), b.reported_latency_ns()];
    let equal_skew = anchor_skew(&a, &b);
    drop((a, b));
    let (left, right) = recorder.finish();
    let equal = median_offset(&left, &right);
    let ratio_db = 20.0 * f64::from(peak(&right) / peak(&left)).log10();

    let recorder = Recorder::start("delay");
    let a = output(&ring, "as-a", 0, 1.0);
    let b = output(&ring, "as-b", 4800, 1.0);
    std::thread::sleep(Duration::from_secs(4));
    let delayed_skew = anchor_skew(&a, &b);
    drop((a, b));
    let (left, right) = recorder.finish();
    let delayed = median_offset(&left, &right);

    let report = format!(
        "offsets {equal} (equal delays) and {delayed} (4800 apart) frames, anchor skews {equal_skew:?} and {delayed_skew:?} frames, latencies {latencies:?} ns"
    );
    assert!(running, "an output ended: {report}");
    // Each output anchors at W less its delay, so where this producer thread
    // stood at each anchor moves it: on a loaded runner the pair once played
    // 1440 frames (three of its blocks) apart at equal delays. That skew is
    // the writer's, not the delay's, and is added back.
    let equal_aligned = equal + equal_skew.0;
    let delayed_aligned = delayed + delayed_skew.0;
    // Null sinks report no delay, and in CI the two played a quantum apart at
    // equal delays (likely driver and follower), so the delay is measured
    // from that baseline. The absolute latency goes unchecked: pw-record's
    // file carries no clock time to set against the time a frame was due.
    let slack = 64 + equal_skew.1;
    assert!(
        equal_aligned.abs() <= slack || (equal_aligned.abs() - 1024).abs() <= slack,
        "{report}"
    );
    // The offsets CI measured fall on a 64-frame grid.
    assert!(
        (delayed_aligned - equal_aligned - 4800).abs() <= slack + delayed_skew.1,
        "{report}"
    );
    assert!((ratio_db + 6.02).abs() <= 0.2, "gain {ratio_db} dB");

    stop.store(true, Ordering::Relaxed);
    producer.join().unwrap();
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn the_whole_system_leaves_audiosync_out() {
    set_default("as-a");
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let filter = graph::Filter::Except(std::process::id());
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(filter),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    // AudioSync plays what it captures on the default output.
    let echo = output(&ring, "as-a", 0, 1.0);
    let path = tone("system", 440.0, 0.5, 30.0);
    let app = detached(&format!("pw-play {}", path.display()));
    std::thread::sleep(Duration::from_millis(1500));
    let playing = ring.take_peak();
    assert!(playing > 0.1, "peak {playing} while an app plays");
    kill(app);
    wait();
    ring.take_peak();
    std::thread::sleep(Duration::from_millis(500));
    let after = ring.take_peak();
    assert!(after < 0.001, "peak {after} after the app stopped");

    let mut child = Command::new("pw-play").arg(&path).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let own = ring.take_peak();
    let _ = child.kill();
    let _ = child.wait();
    assert!(own < 0.001, "peak {own} while AudioSync's own child plays");
    assert_eq!(capture.state(), CaptureState::Running);
    drop(echo);
}

/// A detached player, stopped however the test ends so its tone never
/// reaches the next test.
struct Player(u32);

impl Drop for Player {
    fn drop(&mut self) {
        kill(self.0);
    }
}

/// The default output and the outputs the streams of process `pid` play
/// into, by name.
fn landed(pid: u32) -> (Option<String>, Vec<String>) {
    let graph = Registry::start().unwrap().graph().unwrap();
    let processes = super::procfs::snapshot().unwrap();
    let sinks = graph
        .links
        .values()
        .filter(|link| graph.owner_pid(link.output_node, &processes) == Some(pid))
        .filter_map(|link| graph.nodes.get(&link.input_node))
        .map(|node| node.name().to_owned())
        .collect();
    (graph.default_sink, sinks)
}

/// Waits up to 3 s for a stream of process `pid` to play into `name`;
/// where it played instead when it never did.
fn wait_until_in(pid: u32, name: &str) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let (default, sinks) = landed(pid);
        if sinks.iter().any(|sink| sink == name) {
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(3) {
            return Err(format!(
                "player {pid} plays into {sinks:?}, not {name}; default {default:?}; {:?}",
                processes_listed()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn the_whole_system_follows_a_new_default_without_a_gap() {
    set_default("as-a");
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(graph::Filter::Except(std::process::id())),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    let path = tone("switch", 440.0, 0.5, 30.0);
    let app = Player(detached(&format!("pw-play {}", path.display())));
    if let Err(failure) = wait_until_in(app.0, "as-a") {
        panic!("{failure}");
    }
    std::thread::sleep(Duration::from_millis(500));

    let began = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let poll_stop = Arc::clone(&stop);
    let poll_ring = Arc::clone(&ring);
    let poller = std::thread::spawn(move || {
        let mut polls = Vec::new();
        while !poll_stop.load(Ordering::Relaxed) {
            polls.push((began.elapsed(), poll_ring.take_peak()));
            std::thread::sleep(Duration::from_millis(2));
        }
        polls
    });
    std::thread::sleep(Duration::from_millis(1000));
    let switched = began.elapsed();
    set_default("as-b");
    std::thread::sleep(Duration::from_millis(1500));
    stop.store(true, Ordering::Relaxed);
    let polls = poller.join().unwrap();
    let moved = wait_until_in(app.0, "as-b");
    let state = capture.state();
    drop(app);
    drop(capture);
    set_default("as-a");

    // The polls' start and end count as loud, so a tone that never came
    // back, or never came, is one long gap.
    let loud: Vec<Duration> = std::iter::once(Duration::ZERO)
        .chain(
            polls
                .iter()
                .filter(|(_, peak)| *peak > 0.1)
                .map(|(at, _)| *at),
        )
        .chain(polls.last().map(|(at, _)| *at))
        .collect();
    let gap = loud
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .max()
        .unwrap_or_default();
    let quiet: Vec<Duration> = polls
        .windows(2)
        .filter(|pair| pair[0].1 > 0.1 && pair[1].1 <= 0.1)
        .map(|pair| pair[1].0)
        .collect();
    let loudest = polls
        .iter()
        .fold(0.0_f32, |most, (_, peak)| most.max(*peak));
    if let Err(failure) = moved {
        panic!("the player did not follow the default: {failure}");
    }
    assert_eq!(state, CaptureState::Running);
    // Loud writes land a 1024-frame quantum (21 ms) apart; the rest leaves
    // room for the session manager's own move, which a 100 ms relink poll overran.
    assert!(
        gap <= Duration::from_millis(130),
        "longest stretch without the tone {gap:?}; switched at {switched:?}, \
         first loud poll at {:?}, quiet from {quiet:?}",
        loud.get(1)
    );
    // The tone is at 0.5; captured twice it would read near 1.0.
    assert!(
        loudest < 0.75,
        "peak {loudest}: the player was captured twice"
    );
}

// covers: S477
// On PipeWire 1.0.5 a player goes silent, or crashes, when the capture joining
// and leaving the own sink changes its quantum and it then moves away.
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_player_plays_on_after_each_session_in_the_own_sink() {
    set_default("as-a");
    let registry = Registry::start().unwrap();
    let mut defaults = registry.sink_defaults(DebugLog::default());
    let path = tone("sessions", 440.0, 0.5, 120.0);
    let app = Player(detached(&format!("pw-play {}", path.display())));
    if let Err(failure) = wait_until_in(app.0, "as-a") {
        panic!("{failure}");
    }
    let short = Player(detached(
        "pw-record --target as-a --latency 960 \
         -P '{ stream.capture.sink = true node.dont-reconnect = true }' /dev/null",
    ));
    wait();
    let mut peaks = Vec::new();
    for round in 0..10 {
        defaults
            .set_default(graph::OWN_SINK, Role::Console)
            .unwrap();
        wait();
        let ring = Ring::for_rate(SESSION_RATE).unwrap();
        let (_control, processor) = equalizer();
        let capture = stream::start_plan(
            stream::Plan {
                wiring: stream::Wiring::Links,
                filter: Some(graph::Filter::Except(std::process::id())),
                serial: None,
            },
            ring.writer().unwrap(),
            processor,
            Feeds::default(),
        )
        .unwrap();
        wait();
        drop(capture);
        // The app moves the default about 20 ms after the capture ends.
        std::thread::sleep(Duration::from_millis(10 * round));
        defaults.set_default("as-a", Role::Console).unwrap();
        wait();
        let recorder = Recorder::start(&format!("session-{round}"));
        wait();
        let (heard, _) = recorder.finish();
        peaks.push(heard.iter().fold(0.0_f32, |peak, s| peak.max(s.abs())));
    }
    let alive = Path::new(&format!("/proc/{}", app.0)).exists();
    drop(short);
    assert!(
        alive && peaks.iter().all(|&peak| peak > 0.1),
        "after each session: {peaks:?}; the player still runs: {alive}"
    );
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn one_app_is_captured_alone_and_followed() {
    set_default("as-a");
    let low = tone("low", 440.0, 0.4, 30.0);
    let high = tone("high", 1000.0, 0.4, 30.0);
    let first = detached(&format!("pw-play {}", low.display()));
    let second = detached(&format!("pw-play {}", high.display()));
    wait();

    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(graph::Filter::Trees(vec![first])),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    let recorder = Recorder::start("app");
    let out = output(&ring, "as-b", 0, 1.0);
    let mut written = Vec::new();
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(250));
        let stamp = ring.stamp();
        written.push(format!(
            "{:?} {:?}",
            stamp.map(|stamp| stamp.written),
            capture.state()
        ));
    }
    let captured = ring.take_peak();
    let held = capture.holds_all();
    let failure = capture.failure_reason();
    let rendered = format!("{:?}; {}", out.reported_latency_ns(), out.render_report());
    drop(out);
    let (_, right) = recorder.finish();
    let profile: Vec<String> = right
        .chunks(RATE / 4)
        .map(|window| format!("{:.2}", peak(window)))
        .collect();
    kill(first);
    kill(second);
    drop(capture);
    let tail = &right[right.len().saturating_sub(RATE)..];
    let wanted = power(tail, 440.0);
    let other = power(tail, 1000.0);
    let below_db = 10.0 * (wanted / other.max(1e-30)).log10();
    assert!(
        wanted > 1.0,
        "no 440 Hz played: power {wanted}, captured peak {captured}, links held {held}, \
         {} frames recorded, peaks per 250 ms {profile:?}, output {rendered}, \
         capture W per 250 ms {written:?}, capture failure {failure:?}",
        right.len()
    );
    assert!(below_db >= 40.0, "1 kHz only {below_db} dB down");

    // A shell that plays two short files one after the other: the second
    // stream comes from a new process, linked without a restart.
    let short_low = tone("short-low", 440.0, 0.4, 1.0);
    let short_high = tone("short-high", 1000.0, 0.4, 1.0);
    let shell = detached(&format!(
        "sh -c 'pw-play {}; pw-play {}'",
        short_low.display(),
        short_high.display()
    ));
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(graph::Filter::Trees(vec![shell])),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    ring.take_peak();
    std::thread::sleep(Duration::from_millis(500));
    let second_file = ring.take_peak();
    assert!(second_file > 0.1, "peak {second_file} on the second file");
    let start = Instant::now();
    let shell_proc = PathBuf::from(format!("/proc/{shell}"));
    while shell_proc.exists() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!shell_proc.exists(), "the shell still runs");
    // The capture looks for its apps once a second.
    let quit = Instant::now();
    while capture.state() == CaptureState::Running && quit.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(capture.state(), CaptureState::SourceQuit);
}

/// The volume of output `name`, or a panic naming every node it knows.
fn volume_of(registry: &Registry, name: &str) -> EndpointVolume {
    registry.volume(name).unwrap_or_else(|error| {
        let nodes: Vec<String> = registry
            .graph()
            .map(|graph| {
                graph
                    .nodes
                    .iter()
                    .map(|(id, node)| format!("{id} {} {}", node.class(), node.name()))
                    .collect()
            })
            .unwrap_or_default();
        panic!("{error:?} for {name}; nodes {nodes:?}")
    })
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn an_outputs_own_mute_is_followed_and_undone() {
    let registry = Registry::start().unwrap();
    registry.watch("as-a");
    let id = node_id("as-a").to_string();
    run("wpctl", &["set-mute", &id, "1"]);
    wait();
    assert_eq!(registry.volume_changes(), ["as-a"]);
    assert!(volume_of(&registry, "as-a").muted);
    registry.set_mute("as-a", false).unwrap();
    wait();
    assert!(!volume_of(&registry, "as-a").muted);
    registry.set_level("as-a", 0.5).unwrap();
    wait();
    let level = volume_of(&registry, "as-a").level;
    assert!((level - 0.5).abs() < 0.01, "level {level}");
    registry.set_level("as-a", 1.0).unwrap();
    wait();
}

/// PipeWire's one notice that the own sink became the default never comes,
/// as after a speaker that was gone for 100 ms.
// covers: S473, S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_speaker_plays_again_when_the_notice_of_the_own_sink_is_lost() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    use crate::debug_log::{TEST_FLUSH, read_messages, test_dir};
    set_default("as-a");
    let path = test_dir("lost-notice").join("debug.log");
    let log = DebugLog::new(Some(path.clone()));
    let mut backend = super::open().unwrap();
    backend.set_debug_log(log.clone());
    backend.hold_out_default_sink();
    let endpoints = backend.driver_default_endpoints().expect("the own seam");
    backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
    backend.list_outputs().unwrap();
    backend.set_output_enabled("as-a", true).unwrap();
    registry::LOSES_THE_NOTICE.store(true, Ordering::Release);
    backend.start(&SourceId::WholeSystem).unwrap();
    wait();
    let lost = !registry::LOSES_THE_NOTICE.swap(false, Ordering::AcqRel);
    assert!(lost, "the own sink never became the default");
    let in_use = run("pw-metadata", &["0", "default.audio.sink"]);
    assert!(in_use.contains(graph::OWN_SINK), "{in_use}");
    assert!(backend.playing_ids().is_empty());
    // Past the switch's own check, which comes every 3 s.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(500));
        backend.poll();
    }
    let playing = backend.playing_ids();
    backend.stop();
    wait();
    backend.poll();
    assert_eq!(playing, ["as-a"], "as-a stays silent");
    assert!(log.flush(TEST_FLUSH));
    let said = read_messages(&path)
        .iter()
        .filter(|line| line.ends_with("was lost, read afresh"))
        .count();
    assert_eq!(said, 1);
}

/// A registry whose own sink is configured and was never made, so the move to
/// it doesn't arrive and another default stays told. PipeWire 1.0.5 crashes
/// when another client destroys the sink instead.
fn stuck_before_the_move() -> (Registry, registry::SinkDefaults) {
    set_default("as-a");
    registry::NO_OWN_SINK.store(true, Ordering::Release);
    let registry = Registry::start();
    registry::NO_OWN_SINK.store(false, Ordering::Release);
    let registry = registry.unwrap();
    wait();
    let mut defaults = registry.sink_defaults(DebugLog::default());
    defaults
        .set_default(graph::OWN_SINK, Role::Console)
        .unwrap();
    wait();
    another_is_told(&registry);
    (registry, defaults)
}

/// The default told, which must be another than the own sink; only what
/// changes from here on counts as noted.
fn another_is_told(registry: &Registry) -> Option<String> {
    let told = registry.graph().unwrap().default_sink;
    assert!(told.as_deref().is_some_and(|told| told != graph::OWN_SINK));
    registry.take_outputs_changed();
    told
}

/// Clears the default and writes the own sink again. The same value written
/// twice in a row never leaves the app.
fn write_afresh(registry: &Registry, defaults: &mut registry::SinkDefaults) -> Option<String> {
    defaults.clear_default().unwrap();
    wait();
    defaults
        .set_default(graph::OWN_SINK, Role::Console)
        .unwrap();
    wait();
    another_is_told(registry)
}

/// Starts the session manager anew with an empty state. One that has used the
/// own sink before a chosen one goes back to it by itself once none is
/// chosen, and the app then has no default to write.
fn forget_every_default() {
    let state = crate::debug_log::test_dir("session-manager");
    run("pkill", &["-x", "wireplumber"]);
    wait();
    let started = Command::new("sh")
        .args(["-c", "wireplumber > /dev/null 2>&1 &"])
        .env("XDG_STATE_HOME", state)
        .status();
    assert!(started.unwrap().success());
    wait();
    wait();
}

/// Writes the default in use, as the session manager does.
fn tell_default(name: &str) {
    let value = format!(r#"{{ "name": "{name}" }}"#);
    let key = "default.audio.sink";
    run("pw-metadata", &["0", key, &value, "Spa:String:JSON"]);
    wait();
}

/// How many of 20 looks found another default, and how many asked for it.
fn look_20_times(defaults: &mut registry::SinkDefaults) -> (usize, u32) {
    let before = registry::ASKS.load(Ordering::Acquire);
    let corrected = (0..20).filter(|_| defaults.ask_again()).count();
    let asked = registry::ASKS.load(Ordering::Acquire) - before;
    (corrected, asked)
}

// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_lasting_mismatch_is_asked_about_once_until_the_next_write() {
    let (registry, mut defaults) = stuck_before_the_move();
    let told = registry.graph().unwrap().default_sink;
    let began = Instant::now();
    let first = look_20_times(&mut defaults);
    println!("20 looks with one answer took {:?}", began.elapsed());
    wait();
    let noted = registry.take_outputs_changed();
    let after = registry.graph().unwrap().default_sink;
    write_afresh(&registry, &mut defaults);
    let second = look_20_times(&mut defaults);
    let _ = defaults.clear_default();
    assert_eq!((first, noted, after), ((0, 1), false, told));
    assert_eq!(second, (0, 1));
}

// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_notice_between_two_looks_leaves_nothing_to_ask() {
    let (registry, mut defaults) = stuck_before_the_move();
    let before = registry::ASKS.load(Ordering::Acquire);
    let corrected = defaults.ask_again();
    tell_default(graph::OWN_SINK);
    let told = registry.graph().unwrap().default_sink;
    let looks = look_20_times(&mut defaults);
    let asked = registry::ASKS.load(Ordering::Acquire) - before;
    tell_default("as-a");
    let _ = defaults.clear_default();
    assert_eq!(told.as_deref(), Some(graph::OWN_SINK));
    assert_eq!((corrected, looks, asked), (false, (0, 0), 0));
}

/// The other one of the job's two sinks than the default told.
fn other_than_told(registry: &Registry) -> &'static str {
    match registry.graph().unwrap().default_sink.as_deref() {
        Some("as-b") => "as-a",
        _ => "as-b",
    }
}

/// Another process holds the defaults, and may tell them only after the end
/// of the read; the app then plays on by them without a line in its log.
// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn fifty_fresh_reads_all_bring_the_default() {
    let (registry, mut defaults) = stuck_before_the_move();
    let before = registry::ASKS.load(Ordering::Acquire);
    let mut wrong = Vec::new();
    let mut longest = Duration::ZERO;
    let mut told = None;
    for read in 1..=50 {
        told = write_afresh(&registry, &mut defaults);
        for _look in 0..10 {
            let (began, told_before) = (Instant::now(), registry::TOLD.load(Ordering::Acquire));
            let corrected = defaults.ask_again();
            if registry::ASKS.load(Ordering::Acquire) - before < read {
                continue;
            }
            let took = began.elapsed();
            let without_the_key = registry::TOLD.load(Ordering::Acquire) == told_before;
            longest = longest.max(took);
            let now = registry.graph().unwrap().default_sink;
            if without_the_key || corrected || now != told || took >= Duration::from_millis(200) {
                wrong.push((read, without_the_key, corrected, now, took));
            }
            break;
        }
    }
    let asked = registry::ASKS.load(Ordering::Acquire) - before;
    println!("the longest of {asked} fresh reads took {longest:?}");
    wait();
    let noted = registry.take_outputs_changed();
    let after = registry.graph().unwrap().default_sink;
    let _ = defaults.clear_default();
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!((asked, noted, after), (50, false, told));
}

/// The session manager tells the values again after the end of the read.
// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn values_told_after_the_read_ended_open_no_new_episode() {
    let (registry, mut defaults) = stuck_before_the_move();
    let before = registry::ASKS.load(Ordering::Acquire);
    registry::ENDS_FIRST.store(true, Ordering::Release);
    let (mut corrected, mut none) = (0, 0);
    for _ in 0..20 {
        corrected += u32::from(defaults.ask_again());
        none += u32::from(registry.graph().unwrap().default_sink.is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    registry::ENDS_FIRST.store(false, Ordering::Release);
    let asked = registry::ASKS.load(Ordering::Acquire) - before;
    let _ = defaults.clear_default();
    assert_eq!((corrected, none, asked), (0, 0, 1));
}

/// The default sink's key is gone and its notice lost: the read ends without
/// it and holds nothing up.
// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_read_without_a_default_ends_at_once_and_changes_nothing() {
    let (registry, mut defaults) = stuck_before_the_move();
    registry::LOSES_THE_REMOVAL.store(true, Ordering::Release);
    run("pw-metadata", &["-d", "0", "default.audio.sink"]);
    wait();
    let lost = !registry::LOSES_THE_REMOVAL.swap(false, Ordering::AcqRel);
    let told = registry.graph().unwrap().default_sink;
    registry.take_outputs_changed();
    let began = Instant::now();
    let corrected = [defaults.ask_again(), defaults.ask_again()];
    let took = began.elapsed();
    let noted = registry.take_outputs_changed();
    let after = registry.graph().unwrap().default_sink;
    tell_default("as-a");
    let _ = defaults.clear_default();
    assert!(lost, "the key was never removed");
    assert!(took < Duration::from_millis(200), "{took:?}");
    assert_eq!((corrected, noted, after), ([false, false], false, told));
}

/// A binding that fails leaves the one before in place.
// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_failed_read_leaves_the_defaults_followed() {
    let (registry, mut defaults) = stuck_before_the_move();
    let other = other_than_told(&registry);
    registry::FAILS_TO_BIND.store(true, Ordering::Release);
    let corrected = [defaults.ask_again(), defaults.ask_again()];
    let failed = !registry::FAILS_TO_BIND.swap(false, Ordering::AcqRel);
    tell_default(other);
    let heard = registry.graph().unwrap().default_sink;
    tell_default("as-a");
    let _ = defaults.clear_default();
    assert!(failed, "nothing was asked");
    assert_eq!(corrected, [false, false]);
    assert_eq!(heard.as_deref(), Some(other));
}

/// A limit: another default lasts two looks, so the one ask is spent, and the
/// notice of its end is lost. The speaker is silent until the next write.
// covers: S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_notice_lost_after_the_ask_is_spent_is_mended_by_a_stop_and_a_start() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    set_default("as-a");
    let mut backend = super::open().unwrap();
    backend.hold_out_default_sink();
    let endpoints = backend.driver_default_endpoints().expect("the own seam");
    backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
    backend.list_outputs().unwrap();
    backend.set_output_enabled("as-a", true).unwrap();
    let mut played = Vec::new();
    let mut asked = Vec::new();
    for step in ["start", "another default", "its lost end", "start"] {
        let before = registry::ASKS.load(Ordering::Acquire);
        match step {
            "start" => {
                backend.stop();
                wait();
                backend.start(&SourceId::WholeSystem).unwrap();
            }
            "another default" => tell_default("as-a"),
            _ => {
                registry::LOSES_THE_NOTICE.store(true, Ordering::Release);
                tell_default(graph::OWN_SINK);
                let lost = !registry::LOSES_THE_NOTICE.swap(false, Ordering::AcqRel);
                assert!(lost, "the own sink never became the default again");
            }
        }
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(500));
            backend.poll();
        }
        played.push(!backend.playing_ids().is_empty());
        asked.push(registry::ASKS.load(Ordering::Acquire) - before);
    }
    backend.stop();
    wait();
    backend.poll();
    assert_eq!(played, [true, false, false, true]);
    assert_eq!(asked, [0, 1, 0, 0]);
}

/// The sink `key` of the `default` metadata names, as PipeWire holds it.
fn held_by_pipewire(key: &str) -> String {
    let said = run("pw-metadata", &["0", key]);
    let value = said.split("value:'").nth(1).unwrap_or_default();
    let name = registry::default_name(value.split('\'').next().unwrap_or_default());
    name.unwrap_or_else(|| "nothing".to_owned())
}

/// The ask is spent on a bind that fails, then the write that gives the
/// default back loses its notice, and the speakers come on again. It prints
/// its rows: `undone.py` holds them against the same with `write` opening no
/// episode.
// covers: S473, S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_give_back_whose_notice_is_lost_after_a_spent_ask() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    use crate::debug_log::{TEST_FLUSH, read_messages, test_dir};
    const SPEAKERS: [&str; 2] = ["as-a", "as-b"];
    let mut untested = Vec::new();
    for (chosen, stops) in [(true, true), (true, false), (false, true), (false, false)] {
        set_default("as-a");
        if !chosen {
            forget_every_default();
        }
        let row = format!(
            "ROW {}, {}",
            if chosen { "as-a chosen" } else { "none chosen" },
            if stops { "a Stop" } else { "the last Off" }
        );
        let path = test_dir("lost-give-back").join(format!("{chosen}-{stops}.log"));
        let log = DebugLog::new(Some(path.clone()));
        let mut backend = super::open().unwrap();
        backend.set_debug_log(log.clone());
        backend.hold_out_default_sink();
        let endpoints = backend.driver_default_endpoints().expect("the own seam");
        let mut held = backend.driver_default_endpoints().expect("the own seam");
        backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
        backend.list_outputs().unwrap();
        for id in SPEAKERS {
            backend.set_output_enabled(id, true).unwrap();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        for step in ["on", "the ask spent", "given back", "on again", "stopped"] {
            let before = registry::ASKS.load(Ordering::Acquire);
            match step {
                "the ask spent" => {
                    registry::FAILS_TO_BIND.store(true, Ordering::Release);
                    tell_default("as-a");
                }
                "given back" => {
                    registry::LOSES_THE_CHOICE.store(true, Ordering::Release);
                    if stops {
                        backend.stop();
                    } else {
                        for id in SPEAKERS {
                            backend.set_output_enabled(id, false).unwrap();
                        }
                    }
                }
                "on again" if stops => backend.start(&SourceId::WholeSystem).unwrap(),
                "on again" => {
                    for id in SPEAKERS {
                        backend.set_output_enabled(id, true).unwrap();
                    }
                }
                "stopped" => backend.stop(),
                _ => {}
            }
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                backend.poll();
            }
            let switch = match step {
                "the ask spent" => Some(&registry::FAILS_TO_BIND),
                "given back" => Some(&registry::LOSES_THE_CHOICE),
                _ => None,
            };
            if switch.is_some_and(|switch| switch.swap(false, Ordering::AcqRel)) {
                untested.push(format!("{row}, {step}"));
            }
            println!(
                "{row}, {step}: held {:?}, one configured {:?}, asked {}, plays on {:?}; \
                 PipeWire: configured {}, default {}",
                held.default_id(Role::Console),
                held.is_configured(),
                registry::ASKS.load(Ordering::Acquire) - before,
                backend.playing_ids(),
                held_by_pipewire("default.configured.audio.sink"),
                held_by_pipewire("default.audio.sink"),
            );
        }
        assert!(log.flush(TEST_FLUSH));
        for line in read_messages(&path) {
            if line.contains("default output: ") {
                println!("SAID in {row}: {line}");
            }
        }
    }
    set_default("as-a");
    assert!(untested.is_empty(), "nothing was lost in {untested:?}");
}

/// PipeWire tells the app neither that a default it set was set nor that it
/// came into use: at the move to the own sink, or at the give-back.
// covers: S473, S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_default_set_that_is_never_told_is_read_afresh_once() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    use crate::debug_log::{TEST_FLUSH, read_messages, test_dir};
    let mut wrong = Vec::new();
    for (loses, chosen) in [
        ("on", true),
        ("on", false),
        ("stopped", true),
        ("stopped", false),
    ] {
        set_default("as-a");
        if !chosen {
            forget_every_default();
        }
        let keys = ["default.configured.audio.sink", "default.audio.sink"];
        let had = keys.map(held_by_pipewire);
        let path = test_dir("never-told").join(format!("{loses}-{chosen}.log"));
        let log = DebugLog::new(Some(path.clone()));
        let mut backend = super::open().unwrap();
        backend.set_debug_log(log.clone());
        backend.hold_out_default_sink();
        let endpoints = backend.driver_default_endpoints().expect("the own seam");
        backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
        backend.list_outputs().unwrap();
        backend.set_output_enabled("as-a", true).unwrap();
        for step in ["on", "stopped", "on again", "stopped again", "as-b picked"] {
            let notices: &[&AtomicBool] = match step {
                _ if step != loses => &[],
                "on" => &[&registry::LOSES_THE_MOVE, &registry::LOSES_THE_NOTICE],
                _ => &[&registry::LOSES_THE_CHOICE, &registry::LOSES_THE_RETURN],
            };
            for notice in notices {
                notice.store(true, Ordering::Release);
            }
            let before = registry::ASKS.load(Ordering::Acquire);
            let began = Instant::now();
            match step {
                "on" | "on again" => backend.start(&SourceId::WholeSystem).unwrap(),
                "as-b picked" => set_default("as-b"),
                _ => backend.stop(),
            }
            let took = began.elapsed();
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(500));
                backend.poll();
            }
            let kept = notices
                .iter()
                .filter(|notice| notice.swap(false, Ordering::AcqRel))
                .count();
            assert_eq!(kept, 0, "nothing was lost in {step}");
            let asked = registry::ASKS.load(Ordering::Acquire) - before;
            let plays = backend.playing_ids();
            let held = keys.map(held_by_pipewire);
            println!(
                "LOST IN {loses}, {}, {step}: AudioSync plays on {plays:?}, PipeWire's default \
                 {}, configured {}, asked {asked}, took {took:?}",
                if chosen { "as-a chosen" } else { "none chosen" },
                held[1],
                held[0],
            );
            let right = match step {
                "on" | "on again" => plays == ["as-a"] && held == [graph::OWN_SINK; 2],
                "as-b picked" => plays.is_empty() && held == ["as-b"; 2],
                _ => plays.is_empty() && held == had,
            };
            if !right || asked != u32::from(step == loses) {
                wrong.push(format!("lost in {loses}, {chosen}: {step}"));
            }
        }
        assert!(log.flush(TEST_FLUSH));
        for line in read_messages(&path) {
            if line.contains("default output: ") {
                println!("SAID, lost in {loses}, {chosen}: {line}");
            }
        }
    }
    set_default("as-a");
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The app's first look comes between the move to the own sink and its notice.
// covers: S473, S477
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_look_while_the_notice_is_on_its_way_changes_nothing() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    use crate::debug_log::{TEST_FLUSH, read_messages, test_dir};
    set_default("as-a");
    let path = test_dir("notice-on-its-way").join("debug.log");
    let log = DebugLog::new(Some(path.clone()));
    let mut backend = super::open().unwrap();
    backend.set_debug_log(log.clone());
    backend.hold_out_default_sink();
    let endpoints = backend.driver_default_endpoints().expect("the own seam");
    backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
    backend.list_outputs().unwrap();
    backend.set_output_enabled("as-a", true).unwrap();
    let before = registry::ASKS.load(Ordering::Acquire);
    backend.start(&SourceId::WholeSystem).unwrap();
    for _ in 0..4 {
        backend.poll();
        std::thread::sleep(Duration::from_millis(500));
    }
    let asked = registry::ASKS.load(Ordering::Acquire) - before;
    let playing = backend.playing_ids();
    backend.stop();
    wait();
    backend.poll();
    assert!(log.flush(TEST_FLUSH));
    let messages = read_messages(&path);
    let said = |text: &str| messages.iter().filter(|line| line.contains(text)).count();
    assert_eq!(playing, ["as-a"]);
    assert_eq!(asked, 0);
    assert_eq!(said("default output: moved to the silent endpoint"), 1);
    assert_eq!(said("(as-a) started: "), 1, "{messages:#?}");
    assert_eq!(said("the source plays there itself"), 0);
    assert_eq!(said("was lost"), 0);
}

/// The default output is found muted or at 0, then the desktop unmutes or
/// raises AudioSync's own sink in its place.
// covers: S495, S496, S497
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_speaker_found_muted_or_at_0_comes_back_with_the_own_sink() {
    use crate::audio::backend::{AudioBackend, SourceId};
    use crate::audio::default_output::tests::{Calls, Store};
    set_default("as-a");
    let speaker = node_id("as-a").to_string();
    for muted in [true, false] {
        run("wpctl", &["set-volume", &speaker, "0.7"]);
        if muted {
            run("wpctl", &["set-mute", &speaker, "1"]);
        } else {
            run("wpctl", &["set-volume", &speaker, "0"]);
        }
        wait();
        let mut backend = super::open().unwrap();
        backend.make_master_the_system_volume();
        wait();
        let endpoints = backend.driver_default_endpoints().expect("the own seam");
        backend.set_default_switch(endpoints, Box::new(Store::new(&Calls::default())));
        backend.list_outputs().unwrap();
        for id in ["as-a", "as-b"] {
            backend.set_output_enabled(id, true).unwrap();
        }
        backend.start(&SourceId::WholeSystem).unwrap();
        let settle = |backend: &mut super::driver::PipeWireBackend| {
            for _ in 0..4 {
                wait();
                backend.poll();
            }
        };
        settle(&mut backend);
        let own = node_id(graph::OWN_SINK).to_string();
        let observer = Registry::start().unwrap();
        wait();
        let found = volume_of(&observer, graph::OWN_SINK);
        assert_eq!((found.muted, found.level > 0.0), (muted, muted));
        if muted {
            run("wpctl", &["set-mute", &own, "0"]);
        } else {
            run("wpctl", &["set-volume", &own, "0.7"]);
        }
        settle(&mut backend);
        let heard = volume_of(&observer, "as-a");
        assert!(
            !heard.muted && (heard.level - 0.7).abs() < 0.01,
            "{heard:?}"
        );
        backend.stop();
        settle(&mut backend);
        let left = volume_of(&observer, "as-a");
        assert!(!left.muted && (left.level - 0.7).abs() < 0.01, "{left:?}");
    }
    run("wpctl", &["set-volume", &speaker, "1"]);
    wait();
}

// covers: S496
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn a_level_set_on_an_output_keeps_its_balance() {
    let registry = Registry::start().unwrap();
    let id = node_id("as-b").to_string();
    let props = "{ channelVolumes: [ 0.5, 0.125 ] }";
    run("pw-cli", &["set-param", &id, "Props", props]);
    wait();
    // Through 0, where the channels are equal.
    for level in [0.0, 1.0] {
        registry.set_level("as-b", level).unwrap();
        wait();
    }
    let objects: serde_json::Value = serde_json::from_str(&run("pw-dump", &[&id])).unwrap();
    let volumes = &objects[0]["info"]["params"]["Props"][0]["channelVolumes"];
    let [left, right] = [0, 1].map(|channel| volumes[channel].as_f64().unwrap());
    assert!(
        (left - 1.0).abs() < 0.01 && (right - 0.25).abs() < 0.01,
        "{volumes}"
    );
    run(
        "pw-cli",
        &[
            "set-param",
            &id,
            "Props",
            "{ channelVolumes: [ 1.0, 1.0 ] }",
        ],
    );
    wait();
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon and sinks as-a and as-b"]
fn the_default_input_is_recorded() {
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            "{ factory.name=support.null-audio-sink node.name=mic-feed media.class=Audio/Source/Virtual object.linger=true audio.position=[MONO] }",
        ],
    );
    wait();
    set_default("mic-feed");
    let registry = Registry::start().unwrap();
    let graph = registry.graph().unwrap();
    let (_, node) = graph
        .default_input()
        .expect("mic-feed is the default input");
    let opened_ns = audiosync_core::clock::now_ns();
    let mut microphone = microphone::open(node.name().to_owned(), None, 4.0).unwrap();
    let path = tone("mic", 440.0, 0.5, 1.0);
    // Linked by hand: the session manager links playback to outputs only.
    detached(&format!(
        "pw-play --target 0 -P '{{ node.name = ci-mic-tone }}' {}",
        path.display()
    ));
    std::thread::sleep(Duration::from_millis(300));
    run("pw-link", &["ci-mic-tone", "mic-feed"]);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(microphone.id().device, "mic-feed");
    assert!(microphone.id().rate > 0);
    let recorded = microphone.frames_recorded();
    assert!(
        recorded > microphone.id().rate as usize,
        "{recorded} frames"
    );
    let first = microphone.first_frame_ns().expect("a first frame time");
    // No frame is older than the stream by more than one 1024-frame cycle;
    // the stream's start-up keeps the later bound wider.
    let quantum_ns = 1024 * 1_000_000_000 / u64::from(microphone.id().rate);
    assert!(
        first + quantum_ns >= opened_ns && first < opened_ns + 500_000_000,
        "first frame {first} ns, opened at {opened_ns} ns"
    );
    let samples = microphone.take(0, recorded);
    assert!(peak(&samples) > 0.1, "peak {}", peak(&samples));
    run("pw-cli", &["destroy", &node_id("mic-feed").to_string()]);
}

/// The capture's peak on pair 3-4 of a four-channel source at `positions`,
/// with a tone fed to its first channel only, then to its third as well.
fn pair_peaks(name: &str, positions: [&str; 4]) -> (f32, f32) {
    let feed = format!("pair-feed-{name}");
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            &format!(
                "{{ factory.name=support.null-audio-sink node.name={feed} media.class=Audio/Source/Virtual object.linger=true audio.position=[{}] }}",
                positions.join(" ")
            ),
        ],
    );
    wait();
    let graph = Registry::start().unwrap().graph().unwrap();
    let (_, node) = graph.named(&feed).expect("the source is listed");
    let serial = node.prop("object.serial").unwrap().to_owned();
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_setup(
        stream::Plan {
            wiring: stream::Wiring::Input,
            filter: None,
            serial: Some(serial),
        },
        super::format::input_setup(1, 4),
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    let path = tone(&feed, 440.0, 0.5, 10.0);
    let tone_node = format!("ci-tone-{name}");
    let player = detached(&format!(
        "pw-play --target 0 -P '{{ node.name = {tone_node} }}' {}",
        path.display()
    ));
    std::thread::sleep(Duration::from_millis(300));
    let source = format!("{tone_node}:output_FL");
    run(
        "pw-link",
        &[&source, &format!("{feed}:input_{}", positions[0])],
    );
    wait();
    ring.take_peak();
    std::thread::sleep(Duration::from_millis(500));
    let outside = ring.take_peak();
    run(
        "pw-link",
        &[&source, &format!("{feed}:input_{}", positions[2])],
    );
    wait();
    ring.take_peak();
    std::thread::sleep(Duration::from_millis(500));
    let inside = ring.take_peak();
    assert_eq!(capture.state(), CaptureState::Running);
    drop(capture);
    kill(player);
    run("pw-cli", &["destroy", &node_id(&feed).to_string()]);
    (outside, inside)
}

// covers: S14
#[test]
#[ignore = "needs the CI job's PipeWire daemon"]
fn an_input_plays_the_channel_pair_chosen() {
    let (outside, inside) = pair_peaks("aux", ["AUX0", "AUX1", "AUX2", "AUX3"]);
    assert!(outside < 0.001, "peak {outside} with only AUX0 fed");
    assert!(inside > 0.1, "peak {inside} with AUX2 fed");
}

// covers: S14
#[test]
#[ignore = "needs the CI job's PipeWire daemon"]
fn a_named_input_plays_its_channels_in_order() {
    let (outside, inside) = pair_peaks("named", ["FL", "FR", "RL", "RR"]);
    assert!(outside < 0.001, "peak {outside} with only FL fed");
    assert!(inside > 0.1, "peak {inside} with RL fed");
}

// covers: S487
#[test]
#[ignore = "needs the CI job's PipeWire daemon and sink as-a"]
fn an_app_recording_a_microphone_listens_and_a_level_meter_does_not() {
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            "{ factory.name=support.null-audio-sink node.name=call-mic media.class=Audio/Source/Virtual object.linger=true audio.position=[FL FR] }",
        ],
    );
    wait();
    let folder = std::env::temp_dir();
    let call = detached(&format!(
        "pw-record --target call-mic {}",
        folder.join("audiosync-call.wav").display()
    ));
    let meter = detached(&format!(
        "pw-record -P '{{ stream.capture.sink = true }}' --target as-a {}",
        folder.join("audiosync-meter.wav").display()
    ));
    wait();
    let graph = Registry::start().unwrap().graph().unwrap();
    let processes = super::procfs::snapshot().unwrap();
    let listening = graph.listening_pids(&processes);
    let meter_linked = graph
        .links
        .values()
        .any(|link| graph.owner_pid(link.input_node, &processes) == Some(meter));
    let listed = processes_listed();
    kill(call);
    kill(meter);
    run("pw-cli", &["destroy", &node_id("call-mic").to_string()]);
    assert!(meter_linked, "the meter records nothing; {listed:#?}");
    assert_eq!(listening, [call], "{listed:#?}");
}

#[test]
#[ignore = "needs the CI job's PipeWire daemon, its PulseAudio server and sink as-a"]
fn a_pulseaudio_app_is_found_by_the_process_it_names() {
    set_default("as-a");
    let path = tone("pulse", 440.0, 0.4, 30.0);
    let app = detached(&format!("paplay {}", path.display()));
    wait();
    let ring = Ring::for_rate(SESSION_RATE).unwrap();
    let (_control, processor) = equalizer();
    let capture = stream::start_plan(
        stream::Plan {
            wiring: stream::Wiring::Links,
            filter: Some(graph::Filter::Trees(vec![app])),
            serial: None,
        },
        ring.writer().unwrap(),
        processor,
        Feeds::default(),
    )
    .unwrap();
    wait();
    ring.take_peak();
    std::thread::sleep(Duration::from_millis(500));
    let playing = ring.take_peak();
    let listed = processes_listed();
    kill(app);
    drop(capture);
    assert!(
        playing > 0.1,
        "peak {playing} from paplay, process {app}; listed {listed:#?}"
    );
}
