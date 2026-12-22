//! Runner-only measurement (`.github/workflows/mix-drift.yml` puts this file
//! beside loopback.rs in the build it measures): how far two apps that play at
//! once move apart in AudioSync's mix within an hour, and what the listener
//! loses when the mix puts them right.
//!
//! Each app plays a ramp that climbs for one second and starts again, the music
//! on the left and the game on the right, so every sample says which moment of
//! its app it is. The ramps are read twice: from a process loopback of each app,
//! opened as the mix opens its own, and from the ring the mix writes. One line
//! per app and second goes to a log that mix_drift.py reads.
//!
//! `two_apps` plays sound on the default output: CI runners only.
//! `made_up_clocks` plays nothing: it runs the same mix on two made-up streams,
//! the game's clock a little slow, for what a real one does to the music.

use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use std::{env, thread};

use audiosync_core::eq::equalizer;
use audiosync_core::reader::Reader;
use audiosync_core::ring::Ring;

use super::super::devices::render_endpoints;
use super::*;

const SECOND: f64 = SESSION_RATE as f64;
const BLOCK: usize = SESSION_RATE as usize / 100;
/// The ramp climbs from here by [`HEIGHT`] in one second; silence lies below it.
const FLOOR: f32 = 0.1;
const HEIGHT: f32 = 0.4;
/// Up to this much between two blocks is a clock's drift; more is sound left out or repeated.
const STEP: f64 = SECOND / 1000.0;
/// How far behind the newest frame of the ring the mix is read.
const READ_DELAY: i64 = SESSION_RATE as i64 / 5;
const APP_START: Duration = Duration::from_secs(20);
const PAGE: &str = "<!doctype html><title>game</title><script>
const context = new AudioContext({ sampleRate: 48000 }), sound = context.createBuffer(2, 48000, 48000);
sound.getChannelData(1).forEach((_, n, side) => side[n] = 0.1 + 0.4 * n / 48000);
const game = new AudioBufferSourceNode(context, { buffer: sound, loop: true });
game.connect(context.destination);
game.start();
</script>";
const MUSIC: &str =
    r"av://lavfi:aevalsrc=0.1+0.4*mod(n\,48000)/48000|0:sample_rate=48000:channel_layout=stereo";

/// The short way round the ramp.
fn turn(frames: f64) -> f64 {
    (frames + SECOND / 2.0).rem_euclid(SECOND) - SECOND / 2.0
}

/// One app's ramp as it comes by, in frames.
#[derive(Default)]
struct Track {
    frames: u64,
    silent: u64,
    holes: u64,
    cut: f64,
    doubled: f64,
    /// Silence since the last block that was whole.
    pause: u64,
    in_hole: bool,
    /// The app's own frame less the frame counted here.
    lead: Option<f64>,
}

impl Track {
    fn hear(&mut self, samples: impl Iterator<Item = f32>) {
        let silent = self.silent;
        let mut leads = Vec::new();
        for sample in samples {
            if sample < FLOOR / 2.0 {
                self.silent += 1;
                self.holes += u64::from(!self.in_hole);
                self.in_hole = true;
            } else {
                self.in_hole = false;
                let at = f64::from((sample - FLOOR) / HEIGHT) * SECOND;
                leads.push(at - self.frames as f64);
            }
            self.frames += 1;
        }
        self.pause += self.silent - silent;
        if self.silent > silent || leads.is_empty() {
            return;
        }
        let from = self.lead.unwrap_or(leads[0]);
        let mut steps: Vec<f64> = leads.iter().map(|lead| turn(lead - from)).collect();
        steps.sort_by(f64::total_cmp);
        let step = steps[steps.len() / 2];
        // What the app played meanwhile, less what was heard of it.
        let missed = step + self.pause as f64;
        if self.lead.is_some() && missed.abs() > STEP {
            if missed > 0.0 {
                self.cut += missed;
            } else {
                self.doubled -= missed;
            }
        }
        self.lead = Some(from + step);
        self.pause = 0;
    }

    /// The app's own frames up to here.
    fn played(&self) -> f64 {
        self.frames as f64 + self.lead.unwrap_or(0.0)
    }

    fn counts(&self) -> String {
        format!(
            "{},{},{:.0},{:.0}",
            self.holes, self.silent, self.cut, self.doubled
        )
    }
}

/// One app: a loopback of its own beside the mix's, and its side of the mix.
struct App<S> {
    name: &'static str,
    side: usize,
    opened: Box<Opened<S>>,
    gaps: GapFill,
    captured: Track,
    heard: Track,
}

impl<S: LaneStream> App<S> {
    fn new(name: &'static str, side: usize, opened: Box<Opened<S>>) -> App<S> {
        App {
            name,
            side,
            gaps: GapFill::new(opened.rate),
            opened,
            captured: Track::default(),
            heard: Track::default(),
        }
    }

    fn drain(&mut self, now: u64) -> Result<(), i32> {
        let Opened { stream, input, .. } = &mut *self.opened;
        let (side, track) = (self.side, &mut self.captured);
        let mut deliver = |data: &[u8], frames: usize, silent: bool| {
            input.convert(data, frames, silent, &mut |stereo: &[f32], _| {
                track.hear(stereo.iter().skip(side).step_by(2).copied());
            });
        };
        if stream.drain(&mut self.gaps, &mut deliver)? == 0 {
            let fill = self.gaps.idle(now);
            if fill > 0 {
                deliver(&[], fill, true);
            }
        }
        Ok(())
    }

    fn hear_mix(&mut self, stereo: &[f32]) {
        self.heard
            .hear(stereo.iter().skip(self.side).step_by(2).copied());
    }

    /// `end`: when the last frame captured was played, in seconds; `heard_at`: when the
    /// last frame read of the mix was; the counts are holes and frames silent, cut, doubled.
    fn log(&self, t: f64, log: &mut File) {
        let end = self.gaps.end().unwrap_or(0) as f64 / 1e7;
        let behind = (self.captured.played() - self.heard.played()).rem_euclid(SECOND);
        writeln!(
            log,
            "app t={t:.2} name={} end={end:.7} frames={} played={:.2} heard_at={:.7} captured={} mix={}",
            self.name,
            self.captured.frames,
            self.captured.played(),
            end - behind / SECOND,
            self.captured.counts(),
            self.heard.counts(),
        )
        .expect("the log takes a line");
    }
}

fn work() -> PathBuf {
    let work = PathBuf::from(env::var_os("MIX_DRIFT_WORK").expect("MIX_DRIFT_WORK"));
    fs::create_dir_all(&work).expect("a work folder");
    work
}

/// The apps' process trees, ended with the test.
struct Playing([Child; 2]);

impl Drop for Playing {
    fn drop(&mut self) {
        for app in &self.0 {
            let tree = ["/T", "/F", "/PID", &app.id().to_string()];
            let _ = Command::new("taskkill").args(tree).status();
        }
    }
}

/// Starts the music in mpv, on another sound card's output for `outputs` 2, and
/// the game in Chrome on the default output.
fn play(outputs: &str, work: &std::path::Path) -> Playing {
    let program = |name: &str| env::var(name).unwrap_or_else(|_| panic!("{name}"));
    let found = render_endpoints().expect("outputs").endpoints;
    let card = |name: &str| name.split_once('(').map(|(_, card)| card.to_owned());
    let default = found.iter().find(|output| output.is_default);
    let default = default.expect("a default output");
    let other = found
        .iter()
        .find(|output| card(&output.name) != card(&default.name));
    let music = match outputs {
        "2" => other.expect("another sound card"),
        _ => default,
    };
    println!("music on {}, game on {}", music.name, default.name);
    // mpv names an output by the last part of its endpoint ID.
    let id = music.id.rsplit('.').next().expect("an endpoint ID");
    let mpv = Command::new(program("MIX_DRIFT_MPV"))
        .args([
            "--no-config",
            "--no-video",
            "--no-input-terminal",
            "--msg-level=ao=v",
        ])
        .args([&format!("--audio-device=wasapi/{id}"), MUSIC])
        .stdin(Stdio::null())
        .stdout(File::create(work.join("mpv.log")).expect("a log"))
        .spawn()
        .expect("mpv starts");
    let page = work.join("game.html");
    fs::write(&page, PAGE).expect("a page");
    let profile = env::temp_dir().join("mix-drift-chrome");
    let chrome = Command::new(program("MIX_DRIFT_CHROME"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .arg("--autoplay-policy=no-user-gesture-required")
        .arg(&page)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Chrome starts");
    Playing([mpv, chrome])
}

#[test]
#[ignore = "plays two apps on the default output for an hour: CI runner only"]
fn two_apps() {
    assert!(
        env::var_os("GITHUB_ACTIONS").is_some(),
        "runs on a CI runner only"
    );
    let _com = Apartment::enter().expect("COM");
    let outputs = env::var("MIX_DRIFT_OUTPUTS").expect("MIX_DRIFT_OUTPUTS");
    let minutes = env::var("MIX_DRIFT_MINUTES").expect("MIX_DRIFT_MINUTES");
    let work = work();
    let mut log = File::create(work.join("drift.log")).expect("a log");
    writeln!(log, "run outputs={outputs} minutes={minutes}").expect("a line");
    let seconds = minutes.parse::<f64>().expect("minutes") * 60.0;
    let playing = play(&outputs, &work);
    thread::sleep(APP_START);

    let mut frequency = 0_i64;
    // SAFETY: writes one integer.
    unsafe { QueryPerformanceFrequency(&mut frequency) }.expect("a counter");
    let counters = Arc::new(CaptureCounters::default());
    let mode = LoopbackMode::IncludeTree;
    let pids = playing.0.each_ref().map(Child::id);
    let mut apps = [("music", 0), ("game", 1)].map(|(name, side)| {
        let lane = LoopbackLane::open(pids[side], mode, None, frequency, &counters);
        App::new(name, side, lane.expect("the app's loopback"))
    });
    let ring = Ring::for_rate(SESSION_RATE).expect("a ring");
    let (_control, processor) = equalizer();
    let mix = pids.map(|target_pid| Activation { mode, target_pid });
    let capture = start(
        CaptureTarget::Mix(mix.to_vec()),
        ring.writer().expect("the only writer"),
        processor,
        Feeds::default(),
    )
    .expect("the mix starts");

    let _task = ProAudioTask::join();
    let mut reader = Reader::new(Arc::clone(&ring), SESSION_RATE);
    let mut block = [0.0_f32; BLOCK * 2];
    let mut next = 0_i64;
    let began = now_hns(frequency);
    let mut due = 1.0;
    while due <= seconds {
        thread::sleep(Duration::from_millis(2));
        let now = now_hns(frequency);
        for app in &mut apps {
            app.drain(now).expect("the app plays on");
        }
        while ring.frames_written() as i64 >= next + READ_DELAY {
            let read = reader.read(&mut block, BLOCK, READ_DELAY, SESSION_RATE as i64);
            if read.copied == 0 {
                break;
            }
            next = read.start + BLOCK as i64;
            apps.iter_mut().for_each(|app| app.hear_mix(&block));
        }
        let t = (now - began) as f64 / 1e7;
        if t < due {
            continue;
        }
        assert_eq!(capture.state(), CaptureState::Running);
        for app in &apps {
            app.log(t, &mut log);
            let sounds = app.captured.lead.is_some() && app.heard.lead.is_some();
            assert!(sounds || t < 10.0, "{} isn't heard", app.name);
        }
        if due % 60.0 == 0.0 {
            println!("{} min", due / 60.0);
        }
        due += 1.0;
    }
}

/// An app whose clock runs `ppm` slow: its packets of 10 ms last that much
/// longer, and each comes when it ends.
struct MadeUp {
    ppm: u64,
    now: Arc<AtomicU64>,
    side: usize,
    sent: u64,
}

impl LaneStream for MadeUp {
    fn drain(
        &mut self,
        gaps: &mut GapFill,
        deliver: &mut dyn FnMut(&[u8], usize, bool),
    ) -> Result<usize, i32> {
        let at = |packet: u64| packet * 100_000 + packet * self.ppm / 10;
        let mut packets = 0;
        while at(self.sent + 1) <= self.now.load(Ordering::Relaxed) {
            let (fill, skip, _) = gaps.packet(at(self.sent), BLOCK, false);
            if fill > 0 {
                deliver(&[], fill, true);
            }
            let mut stereo = [0.0_f32; BLOCK * 2];
            for (n, frame) in stereo.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let at = (self.sent as usize * BLOCK + n) % SESSION_RATE as usize;
                frame[self.side] = FLOOR + HEIGHT * at as f32 / SESSION_RATE as f32;
            }
            deliver(as_bytes(&stereo[skip * 2..]), BLOCK - skip, false);
            self.sent += 1;
            packets += 1;
        }
        Ok(packets)
    }

    fn app_exited(&self) -> bool {
        false
    }
}

#[test]
#[ignore = "mixes an hour of made-up sound: for a release build"]
fn made_up_clocks() {
    let work = work();
    for ppm in [20, 50, 100] {
        let now = Arc::new(AtomicU64::new(0));
        let app = |side: usize| {
            Box::new(Opened {
                pid: side as u32 + 1,
                stream: MadeUp {
                    ppm: ppm * side as u64,
                    now: Arc::clone(&now),
                    side,
                    sent: 0,
                },
                input: LaneInput::new(MIX_FORMAT).expect("a format"),
                rate: SESSION_RATE,
            })
        };
        let mut apps = [App::new("music", 0, app(0)), App::new("game", 1, app(1))];
        let mut lanes = MixLanes::new(0);
        for side in [0, 1] {
            assert!(lanes.adopt(app(side), 0).is_ok());
        }
        let mut log = File::create(work.join(format!("made-up-{ppm}.log"))).expect("a log");
        writeln!(log, "run ppm={ppm} minutes=61").expect("a line");
        for wake in 1..=366_000_u64 {
            let at = wake * 100_000;
            now.store(at, Ordering::Relaxed);
            for app in &mut apps {
                app.drain(at).expect("nothing fails");
            }
            let mut heard = |out: &[f32], frames: usize, _: &[bool]| {
                let heard = &out[..frames * 2];
                apps.iter_mut().for_each(|app| app.hear_mix(heard));
            };
            lanes
                .read(at, &mut heard, &mut |_| {})
                .expect("nothing fails");
            if wake % 100 == 0 {
                let t = wake as f64 / 100.0;
                apps.iter().for_each(|app| app.log(t, &mut log));
            }
        }
    }
}
