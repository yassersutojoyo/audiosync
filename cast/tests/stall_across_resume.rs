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
use audiosync_cast::session::{CastSession, Diagnostics, SessionConfig, SessionEvent};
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

/// Runs the session for `limit`, keeping the latest diagnostics and
/// counting recoveries.
fn drive(session: &mut CastSession, limit: Duration, last: &mut Option<Diagnostics>) -> usize {
    let mut recovered = 0;
    let until = Instant::now() + limit;
    while Instant::now() < until {
        session.run_for(Duration::from_millis(50));
        while let Some(event) = session.poll_event() {
            match event {
                SessionEvent::Recovered { .. } => recovered += 1,
                SessionEvent::Diagnostics(diagnostics) => *last = Some(diagnostics),
                _ => {}
            }
        }
    }
    recovered
}

/// The drift 5 s after a `BUFFERING`, ended by `PLAYING` on the same
/// channel or by a dropped channel the sender picks back up.
fn drift_after_rebuffer(drop_channel: bool) -> (Duration, usize, usize) {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device);
    let mut last = None;
    drive(&mut session, Duration::from_millis(1500), &mut last);
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "BUFFERING",
        None,
    )));
    drive(&mut session, Duration::from_millis(300), &mut last);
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
    let recovered = drive(&mut session, Duration::from_secs(5), &mut last);
    let loads = device.payloads(NS_MEDIA, "LOAD").len();
    session.stop();
    device.join();
    let drift = last.map_or(Duration::MAX, |diagnostics| diagnostics.drift);
    (drift, recovered, loads)
}

// covers: C79
#[test]
fn a_rebuffer_ended_on_the_same_channel_stops_the_stall_clock() {
    let (drift, _, loads) = drift_after_rebuffer(false);
    assert_eq!(loads, 1);
    assert!(drift < Duration::from_millis(1500), "drift {drift:?}");
}

// covers: C79
#[test]
fn a_rebuffer_the_channel_drop_cut_short_stops_the_stall_clock_once_it_plays_again() {
    let (drift, recovered, loads) = drift_after_rebuffer(true);
    assert_eq!(recovered, 1, "the sender picks the session back up");
    assert_eq!(loads, 1, "the media session is resumed, not loaded again");
    assert!(
        drift < Duration::from_millis(1500),
        "the device plays again after the resume, yet the stall clock still runs: drift {drift:?}"
    );
}
