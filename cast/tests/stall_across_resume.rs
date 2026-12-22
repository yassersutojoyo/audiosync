//! A device that reported `BUFFERING` when its channel died, and plays again
//! once the sender picks its media session back up (C81, no `LOAD`), stops
//! the stall clock of C79 like a rebuffer ended on a live channel.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::NS_MEDIA;
use audiosync_cast::session::{CastSession, LagRule, SessionConfig, SessionEvent};
use common::{Behavior, Command, FakeDevice, media_status};

struct Feed {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn feed(writer: AudioWriter) -> Feed {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = thread::spawn(move || {
        let block = vec![9i16; 960];
        let start = Instant::now();
        let mut written = 0u32;
        while !flag.load(Ordering::SeqCst) {
            writer.write_i16(&block);
            written += 1;
            let next = start + Duration::from_millis(10) * written;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Feed {
        stop,
        thread: Some(thread),
    }
}

fn start(device: &FakeDevice) -> (CastSession, Feed) {
    let (writer, reader) = audio_ring(48_000);
    let feed = feed(writer);
    let config = SessionConfig {
        addresses: vec![device.address],
        format: StreamFormat::wav(48_000).expect("rate"),
        metadata: Metadata::default(),
        artwork: None,
        group: None,
        records: None,
        fingerprints: None,
        auth: None,
    };
    let selected = Arc::new(AtomicBool::new(true));
    let session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    (session, feed)
}

/// How long the stall clock has run: the drift less its dropped frames, as
/// a feed starved of the CPU drops frames of its own.
fn stall(session: &CastSession) -> Duration {
    let diagnostics = session.diagnostics();
    let dropped = Duration::from_secs_f64(diagnostics.frames_dropped as f64 / 48_000.0);
    diagnostics.drift - dropped
}

/// Runs the session until its stall is `done`, 20 s at most, and tells
/// whether it was and how many recoveries there were.
fn drive(session: &mut CastSession, mut done: impl FnMut(Duration) -> bool) -> (bool, usize) {
    let mut recovered = 0;
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            recovered += usize::from(matches!(event, SessionEvent::Recovered { .. }));
        }
        if done(stall(session)) {
            return (true, recovered);
        }
    }
    (false, recovered)
}

/// Whether the stall clock a `BUFFERING` started stands still after
/// `PLAYING` on the same channel or after a dropped channel the sender picks
/// back up, with the recoveries and the `LOAD`s.
fn stops_after_rebuffer(drop_channel: bool) -> (bool, usize, usize) {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    // A position poll's PLAYING would end the stall on the old channel.
    session.set_lag_rule(LagRule {
        poll: Duration::from_secs(60),
        ..LagRule::default()
    });
    session.run_for(Duration::from_millis(1500));
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    let (began, _) = drive(&mut session, |stall| stall > Duration::ZERO);
    assert!(began, "the BUFFERING starts the stall clock");
    if drop_channel {
        device.send(Command::DropConnection);
    } else {
        device.send(Command::Send(media_status(
            "transport-1",
            0,
            1,
            "PLAYING",
            None,
        )));
    }
    let mut before = Duration::ZERO;
    let (stopped, recovered) = drive(&mut session, |stall| {
        std::mem::replace(&mut before, stall) == stall
    });
    let loads = device.payloads(NS_MEDIA, "LOAD").len();
    session.stop();
    device.join();
    (stopped, recovered, loads)
}

// covers: C79
#[test]
fn a_rebuffer_ended_on_the_same_channel_stops_the_stall_clock() {
    let (stopped, _, loads) = stops_after_rebuffer(false);
    assert_eq!(loads, 1);
    assert!(stopped, "the stall clock still runs");
}

// covers: C79
#[test]
fn a_rebuffer_the_channel_drop_cut_short_stops_the_stall_clock_once_it_plays_again() {
    let (stopped, recovered, loads) = stops_after_rebuffer(true);
    assert_eq!(recovered, 1, "the sender picks the session back up");
    assert_eq!(loads, 1, "the media session is resumed, not loaded again");
    assert!(
        stopped,
        "the device plays again after the resume, yet the stall clock still runs"
    );
}
