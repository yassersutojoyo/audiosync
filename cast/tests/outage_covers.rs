//! A Cast device that is switched off while its row stays on: the session
//! reconnects for as long as the row is on (C81), and the host hands every
//! new track's metadata and cover to the worker meanwhile. Only the latest
//! is of use, for the next `LOAD` (C54), so the memory held for them must
//! not grow with the number of tracks played during the outage.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, audio_ring};
use audiosync_cast::discovery::DeviceId;
use audiosync_cast::host::{CastHost, CastTarget, DeviceMemory, HostEvent};
use audiosync_cast::media::Metadata;
use audiosync_cast::session::SessionEvent;
use common::{Behavior, FakeDevice};

/// The bytes allocated and not yet freed, in the whole test process.
static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: every call goes to the system allocator unchanged; the counter is
// an atomic.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: the caller's contract, passed on.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(
            new_size as isize - layout.size() as isize,
            Ordering::Relaxed,
        );
        // SAFETY: the caller's contract, passed on.
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const A: DeviceId = DeviceId([0xA1; 16]);
/// A cover as the hosts send it; the interface takes up to 8 MiB.
const COVER_BYTES: usize = 256 * 1024;
/// A night of music with the device off: about 3 hours of 3-minute tracks.
const TRACKS: usize = 64;
/// The latest track and cover, with room to spare.
const ALLOWED_GROWTH: isize = 2 * 1024 * 1024;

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

/// A PNG header of 64 by 64 pixels, padded to the size of a real cover.
fn cover() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&64u32.to_be_bytes());
    png.extend_from_slice(&64u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0]);
    png.resize(COVER_BYTES, 0);
    png
}

// covers: C54
#[test]
fn tracks_played_while_a_device_is_unreachable_do_not_pile_up_in_memory() {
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
    assert!(
        wait_for(&host, Duration::from_secs(15), |event| matches!(
            event,
            HostEvent::Started { .. }
        )),
        "the session starts"
    );
    // Powered off: the channel drops and nothing listens any more.
    device.join();
    assert!(
        wait_for(&host, Duration::from_secs(15), |event| matches!(
            event,
            HostEvent::Session {
                event: SessionEvent::ConnectFailed { .. },
                ..
            }
        )),
        "the session reconnects"
    );
    assert_eq!(host.playing(), Some(A), "the row stays on");

    let cover = cover();
    let before = LIVE.load(Ordering::Relaxed);
    for _ in 0..TRACKS {
        // What both hosts do at each track change while a session exists.
        host.set_metadata(Metadata::default());
        host.set_artwork(cover.clone());
        thread::sleep(Duration::from_millis(20));
        while host.poll_event().is_some() {}
    }
    // Time for the worker to take what it is going to take.
    thread::sleep(Duration::from_secs(1));
    while host.poll_event().is_some() {}
    let grown = LIVE.load(Ordering::Relaxed) - before;

    host.stop();
    assert!(host.shutdown(), "the worker ends");
    assert!(
        grown <= ALLOWED_GROWTH,
        "{TRACKS} tracks of {COVER_BYTES} bytes of cover each, played while the device was \
         unreachable, left {grown} bytes held: every one of them waits in the worker's queue \
         until the device comes back"
    );
}
