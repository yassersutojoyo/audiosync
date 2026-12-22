//! A rig for the fault an outside user's Cast groups showed: a pair that
//! plays further and further behind while the connection stays alive, the
//! sender's queue stays empty and the drift count stays flat, because the
//! device reads the stream at real time. Each case runs once with C143's
//! reload switched off (a margin no lag reaches), where the lag shows, and
//! once with the rule, scaled down. The fake's position tells the truth, so
//! the sender's lag is the device's own.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::session::{CastSession, LagRule, SessionConfig, SessionEvent};
use common::{Behavior, Command, FakeDevice};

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

fn start(device: &FakeDevice, rule: LagRule) -> (CastSession, Feed) {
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
    let mut session = CastSession::start(config, reader, selected, |_, _| {}).expect("plays");
    session.set_lag_rule(rule);
    (session, feed)
}

/// C143 scaled down: settle 10 s to 1 s, margin 1.5 s to 1 s, spacing
/// 60 s to 3 s.
fn rule() -> LagRule {
    LagRule {
        poll: Duration::from_millis(100),
        fast_poll: Duration::from_millis(50),
        settle: Duration::from_secs(1),
        margin: Duration::from_secs(1),
        spacing: Duration::from_secs(3),
        max_spacing: Duration::from_secs(8),
        ..LagRule::default()
    }
}

/// The sender before C143: the same polls, a margin no lag reaches.
fn rule_off() -> LagRule {
    LagRule {
        margin: Duration::from_secs(3600),
        ..rule()
    }
}

#[derive(Default)]
struct Seen {
    lags: Vec<Duration>,
    reloads: usize,
}

impl Seen {
    fn watch(&mut self, session: &mut CastSession, time: Duration) {
        let until = Instant::now() + time;
        while Instant::now() < until {
            session.run_for(Duration::from_millis(50));
            while let Some(event) = session.poll_event() {
                match event {
                    SessionEvent::Diagnostics(diagnostics) => {
                        self.lags.extend(diagnostics.receiver_lag);
                    }
                    SessionEvent::LagReload { .. } => self.reloads += 1,
                    _ => {}
                }
            }
        }
    }

    fn last(&self) -> Duration {
        *self.lags.last().expect("a lag")
    }
}

/// Plays 3 s at real time, then 16 s with the device's clock at 80% while it
/// reads at real time; returns the usual lag, the lag halfway and what was seen
/// in the slow part.
fn slow_clock(rule: LagRule) -> (Duration, Duration, Seen) {
    let device = FakeDevice::start(Behavior::default());
    let (mut session, _feed) = start(&device, rule);
    let mut before = Seen::default();
    before.watch(&mut session, Duration::from_secs(3));
    let usual = before.last();
    device.send(Command::ClockAt(0.8));
    let mut slow = Seen::default();
    slow.watch(&mut session, Duration::from_secs(8));
    let halfway = slow.last();
    slow.watch(&mut session, Duration::from_secs(8));
    session.stop();
    device.join();
    eprintln!(
        "usual {usual:?}, halfway {halfway:?}, lags {:?}, {} reloads",
        slow.lags, slow.reloads
    );
    (usual, halfway, slow)
}

#[test]
fn without_the_reload_a_slow_clock_leaves_the_device_further_behind_by_the_minute() {
    let (usual, halfway, slow) = slow_clock(rule_off());
    assert_eq!(slow.reloads, 0);
    assert!(halfway > usual + Duration::from_millis(800), "{halfway:?}");
    assert!(
        slow.last() > halfway + Duration::from_millis(800),
        "the lag grows: {:?} after {halfway:?}",
        slow.last()
    );
}

// covers: C143
#[test]
fn a_device_whose_clock_runs_slow_while_it_reads_on_is_kept_near_its_usual_lag() {
    let rule = rule();
    let (usual, _, slow) = slow_clock(rule);
    // The lag crosses the margin about 5 s after each LOAD, past the spacing,
    // so every reload holds and they come one crossing apart.
    assert!(slow.reloads >= 2, "{} reloads", slow.reloads);
    let most = slow.lags.iter().max().copied().expect("lags");
    assert!(
        most <= usual + rule.margin * 2,
        "the lag stays near the margin over the usual {usual:?}: at most {most:?}"
    );
}

/// A device that says `PLAYING`, then `BUFFERING` for 3 s (the field's
/// 7 s, scaled) while it reads at real time, then plays on from where it
/// stopped, its position never having moved before; what was seen after.
fn buffers_at_start(rule: LagRule) -> Seen {
    let device = FakeDevice::start(Behavior {
        hold_position: Some((0.0, Duration::from_secs(3))),
        ..Behavior::default()
    });
    let (mut session, _feed) = start(&device, rule);
    device.send(Command::Buffering(true));
    // The fake's position starts 1 s after its LOAD, so its hold ends 4 s in.
    let held_until = device.load_times()[0] + Duration::from_secs(4);
    let mut seen = Seen::default();
    seen.watch(
        &mut session,
        held_until.saturating_duration_since(Instant::now()),
    );
    device.send(Command::Buffering(false));
    seen.watch(&mut session, Duration::from_secs(8));
    session.stop();
    device.join();
    eprintln!("lags {:?}, {} reloads", seen.lags, seen.reloads);
    seen
}

#[test]
fn without_the_reload_a_start_up_buffering_leaves_the_device_behind() {
    let seen = buffers_at_start(rule_off());
    assert_eq!(seen.reloads, 0);
    assert!(seen.last() >= Duration::from_secs(3), "{:?}", seen.last());
}

// Not a C143 marker: C143 leaves out a stand-still before the position first
// moved, and the field's start-up buffering is one; this test says it is heard.
#[test]
fn a_start_up_buffering_before_the_position_moves_is_loaded_again() {
    let rule = rule();
    let seen = buffers_at_start(rule);
    assert!(seen.reloads >= 1, "{} reloads", seen.reloads);
    // The fake's usual lag is its 1 s start-up buffer.
    assert!(
        seen.last() <= Duration::from_secs(1) + rule.margin,
        "the device ends within the margin of its usual lag: {:?}",
        seen.last()
    );
}
