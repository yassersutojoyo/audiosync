//! A player paused and resumed at the source, as a user pausing VLC does:
//! the device must hear one silent stretch as long as the pause and the
//! audio again right after it, on the same stream with no reload, whether
//! the capture delivers zeros (a whole-system tap) or nothing (a tap on an
//! app that stopped playing).

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use audiosync_cast::audio::{StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::NS_MEDIA;
use audiosync_cast::session::{CastSession, SessionConfig, SessionEvent};
use audiosync_cast::stream::ServerEvent;
use common::{Behavior, FakeDevice, http};

const MUSIC: i16 = 9;
const PLAY: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_secs(5);
const RESUMED: Duration = Duration::from_secs(3);
/// Slack for the pump's 100 ms underrun wait and a busy runner's timing.
const MARGIN: Duration = Duration::from_millis(400);
/// A longer gap than this between two writes of music brings the pump's
/// silence (C52).
const LATE: Duration = Duration::from_millis(100);
const WAV_BYTES_PER_SECOND: f64 = 192_000.0;

#[derive(Clone, Copy)]
enum Paused {
    Zeros,
    Nothing,
}

fn config(device: &FakeDevice) -> SessionConfig {
    SessionConfig {
        addresses: vec![device.address],
        format: StreamFormat::wav(48_000).expect("rate"),
        metadata: Metadata::default(),
        artwork: None,
        group: None,
        records: None,
        fingerprints: None,
        auth: None,
    }
}

/// Body bytes the device read over each phase, every session event, and
/// each gap over [`LATE`] between two writes of music: the pause, and the
/// time a busy machine kept the feeder from writing.
struct Run {
    phase_bytes: Vec<(Duration, usize)>,
    events: Vec<SessionEvent>,
    gaps: Vec<Duration>,
}

fn play_pause_resume(device: &FakeDevice, paused: Paused) -> Run {
    let (writer, reader) = audio_ring(48_000);
    let selected = Arc::new(AtomicBool::new(true));
    // Music feeds before the start so the first fetch has audio to send.
    let mode = Arc::new(Mutex::new(Some(MUSIC)));
    let done = Arc::new(AtomicBool::new(false));
    let (feed_mode, feed_done) = (Arc::clone(&mode), Arc::clone(&done));
    let feeder = thread::spawn(move || {
        let start = Instant::now();
        let mut ticks = 0u32;
        let mut gaps = Vec::new();
        let mut last = start;
        while !feed_done.load(Ordering::SeqCst) {
            if let Some(value) = *feed_mode.lock().expect("mode") {
                if value == MUSIC {
                    let now = Instant::now();
                    gaps.push(now.duration_since(last));
                    last = now;
                }
                writer.write_i16(&[value; 960]);
            }
            ticks += 1;
            let next = start + Duration::from_millis(10) * ticks;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        gaps.push(last.elapsed());
        gaps.retain(|gap| *gap > LATE);
        gaps
    });
    let mut session =
        CastSession::start(config(device), reader, selected, |_, _| {}).expect("plays");
    let pause_value = match paused {
        Paused::Zeros => Some(0),
        Paused::Nothing => None,
    };
    let mut events = Vec::new();
    let mut phase_bytes = Vec::new();
    for (value, length) in [
        (Some(MUSIC), PLAY),
        (pause_value, PAUSE),
        (Some(MUSIC), RESUMED),
    ] {
        *mode.lock().expect("mode") = value;
        let (began, before) = (Instant::now(), device.bytes_read());
        while began.elapsed() < length {
            session.run_for(Duration::from_millis(50));
            events.extend(std::iter::from_fn(|| session.poll_event()));
        }
        phase_bytes.push((began.elapsed(), device.bytes_read() - before));
    }
    done.store(true, Ordering::SeqCst);
    let gaps = feeder.join().expect("feeder");
    session.stop();
    Run {
        phase_bytes,
        events,
        gaps,
    }
}

/// The lengths in frames of each run of silence between audio, and of the
/// one the stream ended in.
fn silent_runs(device: &FakeDevice) -> (Vec<usize>, usize) {
    let body = device.fetches()[0].body.clone();
    let frames: Vec<bool> = http::chunks(&body)
        .iter()
        .skip(1)
        .flat_map(|chunk| chunk.as_chunks::<4>().0.iter())
        .map(|frame| frame.iter().any(|byte| *byte != 0))
        .collect();
    let first = frames.iter().position(|audible| *audible).expect("audio");
    let mut runs = Vec::new();
    let mut run = 0;
    for audible in &frames[first..] {
        if *audible {
            if run > 0 {
                runs.push(std::mem::take(&mut run));
            }
        } else {
            run += 1;
        }
    }
    (runs, run)
}

fn check(paused: Paused) {
    let device = FakeDevice::start(Behavior::default());
    let run = play_pause_resume(&device, paused);
    assert_eq!(device.payloads(NS_MEDIA, "LOAD").len(), 1, "a reload");
    let fetches = device.fetches();
    assert_eq!(fetches.len(), 1, "the device fetched again");
    let unexpected: Vec<&SessionEvent> = run
        .events
        .iter()
        .filter(|event| {
            !matches!(
                event,
                SessionEvent::Playing
                    | SessionEvent::Diagnostics(_)
                    | SessionEvent::Volume(..)
                    | SessionEvent::DeviceAuth { .. }
                    | SessionEvent::DeviceState(_)
                    | SessionEvent::Stream(
                        ServerEvent::Fetch { .. }
                            | ServerEvent::InputSilent { .. }
                            | ServerEvent::InputSound { .. }
                    )
            )
        })
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
    // The device keeps reading at real time through the pause and after
    // it: no gap while the source is silent, no burst once it plays again.
    for (index, (length, bytes)) in run.phase_bytes.iter().enumerate() {
        let expected = length.as_secs_f64() * WAV_BYTES_PER_SECOND;
        let slack = MARGIN.as_secs_f64() * WAV_BYTES_PER_SECOND;
        assert!(
            (*bytes as f64 - expected).abs() <= slack,
            "phase {index}: {bytes} bytes in {length:?}, expected {expected:.0}"
        );
    }
    let (runs, tail) = silent_runs(&device);
    assert!(tail < 48_000, "the audio did not come back: {runs:?}");
    let pause = run.gaps.iter().max().copied().unwrap_or_default();
    let late = run.gaps.iter().sum::<Duration>() - pause;
    // A feeder a loaded runner starts late gets the pump's underrun silence
    // for as long; only the pause may last seconds.
    let (long, short): (Vec<usize>, Vec<usize>) = runs.iter().partition(|run| **run >= 48_000);
    assert_eq!(long.len(), 1, "silent runs in frames: {runs:?}");
    let silent = Duration::from_secs_f64(long[0] as f64 / 48_000.0);
    assert!(
        silent.abs_diff(pause) <= MARGIN,
        "{silent:?} of silence for a {pause:?} pause"
    );
    let stray = short.iter().sum::<usize>() + tail;
    let stray = Duration::from_secs_f64(stray as f64 / 48_000.0);
    assert!(
        stray <= MARGIN + late,
        "{stray:?} of other silence, the feeder late for {late:?}: {runs:?}"
    );
    device.join();
}

// covers: C52, C64
#[test]
fn a_pause_that_captures_zeros_then_a_resume_plays_on_the_same_stream_within_the_margin() {
    check(Paused::Zeros);
}

// covers: C52, C64
#[test]
fn a_pause_that_captures_nothing_then_a_resume_plays_on_the_same_stream_within_the_margin() {
    check(Paused::Nothing);
}

/// The milliseconds after `key` in a stream event's log text.
fn logged_ms(text: &str, key: &str) -> Option<u64> {
    let rest = &text[text.find(key)? + key.len()..];
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

// covers: C52
#[test]
fn the_log_shows_the_input_going_silent_and_the_sound_returning_with_the_silence_length() {
    let device = FakeDevice::start(Behavior::default());
    let run = play_pause_resume(&device, Paused::Zeros);
    let logged: Vec<String> = run
        .events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Stream(stream) => Some(format!("{stream:?}")),
            _ => None,
        })
        .filter(|text| text.starts_with("Input"))
        .collect();
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged[0].starts_with("InputSilent"), "{logged:?}");
    let held = logged_ms(&logged[0], "held_ms: ").expect("held_ms");
    assert!((1000..1200).contains(&held), "{logged:?}");
    assert!(logged[1].starts_with("InputSound"), "{logged:?}");
    let silent = logged_ms(&logged[1], "silent_ms: ").expect("silent_ms");
    let pause = PAUSE.as_millis() as u64;
    assert!(
        silent.abs_diff(pause) <= MARGIN.as_millis() as u64,
        "{silent} ms for a {pause} ms pause: {logged:?}"
    );
    device.join();
}
