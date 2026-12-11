//! While a Cast device is unreachable the worker takes no commands, so
//! every Resync asked for meanwhile waits for its return. One `LOAD` answers
//! them all; one each would be a gap of seconds after another.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, audio_ring};
use audiosync_cast::discovery::DeviceId;
use audiosync_cast::host::{CastHost, CastTarget, DeviceMemory, HostEvent};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::NS_MEDIA;
use audiosync_cast::session::SessionEvent;
use common::{Behavior, Command, FakeDevice};

const A: DeviceId = DeviceId([0xA1; 16]);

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

fn wait_for(host: &CastHost, limit: Duration, mut done: impl FnMut(&HostEvent) -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        while let Some(event) = host.poll_event() {
            if done(&event) {
                return true;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

fn recovered(event: &HostEvent) -> bool {
    matches!(
        event,
        HostEvent::Session {
            event: SessionEvent::Recovered { .. },
            ..
        }
    )
}

fn loads(device: &FakeDevice) -> usize {
    device.payloads(NS_MEDIA, "LOAD").len()
}

/// The `LOAD`s one outage of about 1 s adds, with `resyncs` asked during it.
fn loads_for_an_outage(resyncs: usize) -> usize {
    let device = FakeDevice::start(Behavior::default());
    let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
    let (writer, reader) = audio_ring(48_000);
    let _feed = feed(writer);
    let target = CastTarget {
        id: A,
        addresses: vec![device.address],
        group: None,
        records: None,
    };
    host.start(target, 48_000, Metadata::default(), reader)
        .expect("starts");
    assert!(wait_for(&host, Duration::from_secs(15), |event| matches!(
        event,
        HostEvent::Started { .. }
    )));
    // The first reconnect is immediate; the second waits 1 s (C81).
    device.send(Command::DropConnection);
    assert!(wait_for(&host, Duration::from_secs(10), recovered));
    thread::sleep(Duration::from_millis(500));
    let before = loads(&device);
    device.send(Command::DropConnection);
    thread::sleep(Duration::from_millis(300));
    for _ in 0..resyncs {
        host.resync();
    }
    assert!(wait_for(&host, Duration::from_secs(10), recovered));
    // Each queued Resync takes a LOAD and a fetch; give them time.
    let until = Instant::now() + Duration::from_secs(8);
    let mut last = (loads(&device), Instant::now());
    while Instant::now() < until && last.1.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(50));
        let now = loads(&device);
        if now != last.0 {
            last = (now, Instant::now());
        }
    }
    let added = loads(&device) - before;
    host.stop();
    wait_for(&host, Duration::from_secs(5), |event| {
        matches!(event, HostEvent::Ended { .. })
    });
    assert!(host.shutdown());
    added
}

// covers: C79
#[test]
fn resyncs_asked_during_an_outage_become_at_most_one_load_on_return() {
    let plain = loads_for_an_outage(0);
    let with_resyncs = loads_for_an_outage(3);
    assert!(
        with_resyncs <= plain + 1,
        "an outage alone adds {plain} LOADs; with 3 Resyncs asked during it the device \
         gets {with_resyncs}, one gap after the other"
    );
}
