//! C143 polls the device's position only while it plays and is not paused
//! (C113): a device paused on its own gets no `GET_STATUS` every interval.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::NS_MEDIA;
use audiosync_cast::session::{CastSession, LagRule, SessionConfig, SessionEvent};
use common::{Behavior, Command, FakeDevice, OnMediaStatus, media_status};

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

fn polls(device: &FakeDevice) -> usize {
    device.payloads(NS_MEDIA, "GET_STATUS").len()
}

// covers: C143
#[test]
fn a_paused_device_is_not_polled_for_its_position() {
    // A paused device answers a media GET_STATUS with PAUSED.
    let device = FakeDevice::start(Behavior {
        on_media_status: OnMediaStatus::Paused,
        ..Behavior::default()
    });
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer);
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
    let mut session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    session.set_lag_rule(LagRule {
        poll: Duration::from_millis(100),
        ..LagRule::default()
    });
    device.send(Command::Send(media_status(
        "transport-1",
        0,
        1,
        "PAUSED",
        None,
    )));
    let until = Instant::now() + Duration::from_secs(3);
    let mut paused = false;
    while !paused && Instant::now() < until {
        session.run_for(Duration::from_millis(20));
        while let Some(event) = session.poll_event() {
            paused |= matches!(event, SessionEvent::Paused);
        }
    }
    assert!(paused, "the pause is seen");
    // One poll may already be on its way.
    session.run_for(Duration::from_millis(200));
    let before = polls(&device);
    session.run_for(Duration::from_secs(1));
    let after = polls(&device);
    session.stop();
    device.join();
    assert_eq!(
        after - before,
        0,
        "{} position polls in 1 s of pause (poll interval 100 ms)",
        after - before
    );
}
