//! What a level or a mute still unanswered at a dropped channel does once
//! the session is back: the last one the user chose stays, and one set
//! elsewhere since is followed.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, StreamFormat, audio_ring};
use audiosync_cast::media::Metadata;
use audiosync_cast::message::{NS_RECEIVER, PLATFORM};
use audiosync_cast::session::{CastSession, SessionConfig, SessionEvent};
use common::{Behavior, Command, FakeDevice, json_message};
use serde_json::{Value, json};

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

/// A playing session whose events, those of a recovery included, all land
/// in `seen` in order, as a host that keeps reading gets them.
struct Player {
    device: FakeDevice,
    session: CastSession,
    seen: Arc<Mutex<Vec<SessionEvent>>>,
    _feed: Feed,
}

impl Player {
    #[allow(clippy::result_large_err)]
    fn start(behavior: Behavior) -> Player {
        let device = FakeDevice::start(behavior);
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
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        session.set_recovery_sink(Box::new(move |event| {
            sink.lock().expect("seen").push(event);
            Ok(())
        }));
        let mut player = Player {
            device,
            session,
            seen,
            _feed: feed,
        };
        player.run(200);
        player
    }

    fn run(&mut self, millis: u64) {
        let until = Instant::now() + Duration::from_millis(millis);
        while Instant::now() < until {
            self.session.run_for(Duration::from_millis(20));
            while let Some(event) = self.session.poll_event() {
                self.seen.lock().expect("seen").push(event);
            }
        }
    }

    /// Mutes the device and waits for its answer.
    fn mute(&mut self) {
        self.session.set_muted(true).expect("sent");
        self.run(300);
        assert!(self.session.volume().expect("volume").muted);
    }

    /// Stops the device reading, so nothing `act` asks for arrives.
    fn cut_off(&mut self, act: impl FnOnce(&mut Player)) {
        self.device.send(Command::Stall);
        self.run(100);
        act(self);
    }

    /// Drops the connection with the device at `level` and `muted`, its app
    /// gone when `restarted`, and runs the session past the recovery;
    /// returns what the host saw and the `SET_VOLUME`s the device got since.
    fn come_back(
        &mut self,
        level: f64,
        muted: bool,
        restarted: bool,
    ) -> (Vec<SessionEvent>, Vec<Value>) {
        self.seen.lock().expect("seen").clear();
        let before = self.volumes().len();
        self.device.send(Command::SetVolume(level, muted));
        if restarted {
            self.device.send(Command::ClearApps);
        }
        self.device.send(Command::DropConnection);
        let until = Instant::now() + Duration::from_secs(15);
        while !self.recovered() {
            assert!(
                Instant::now() < until,
                "{:?}",
                self.seen.lock().expect("seen")
            );
            self.run(50);
        }
        self.run(500);
        let seen = std::mem::take(&mut *self.seen.lock().expect("seen"));
        (seen, self.volumes().split_off(before))
    }

    fn recovered(&self) -> bool {
        self.seen
            .lock()
            .expect("seen")
            .iter()
            .any(|event| matches!(event, SessionEvent::Recovered { .. }))
    }

    fn volumes(&self) -> Vec<Value> {
        self.device
            .payloads(NS_RECEIVER, "SET_VOLUME")
            .into_iter()
            .map(|payload| payload["volume"].clone())
            .collect()
    }

    /// The level and mute the device reports now.
    fn plays_at(&self) -> (f64, bool) {
        let volume = self.session.volume().expect("volume");
        (volume.level, volume.muted)
    }

    fn stop(self) {
        self.session.stop();
        self.device.join();
    }
}

fn levels(sent: &[Value]) -> Vec<f64> {
    sent.iter()
        .filter_map(|volume| volume["level"].as_f64())
        .collect()
}

/// A status the device sends on its own at `level`.
fn report(level: f64) -> Command {
    Command::Send(json_message(
        PLATFORM,
        "*",
        NS_RECEIVER,
        json!({"type": "RECEIVER_STATUS", "requestId": 0, "status": {
            "volume": {"level": level, "muted": false, "controlType": "attenuation", "stepInterval": 0.05},
        }}),
    ))
}

// covers: C70, C81
#[test]
fn a_level_the_speaker_never_got_is_sent_again_after_the_outage() {
    for ours in [0.3, 0.0] {
        let mut player = Player::start(Behavior::default());
        player.cut_off(|player| player.session.set_volume(ours).expect("sent"));
        let (_, sent) = player.come_back(0.4, false, false);
        assert_eq!(levels(&sent), [ours], "{sent:?}");
        assert_eq!(player.plays_at(), (ours, false));
        player.stop();
    }
}

// covers: C70, C81
#[test]
fn a_level_the_speaker_got_before_the_outage_is_not_sent_again() {
    let mut player = Player::start(Behavior::default());
    player.cut_off(|player| player.session.ask_volume(7, 0.3).expect("sent"));
    let (seen, sent) = player.come_back(0.3, false, false);
    assert!(sent.is_empty(), "{sent:?}");
    let reported = seen
        .iter()
        .position(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level == 0.3));
    let given_up = seen
        .iter()
        .position(|event| matches!(event, SessionEvent::VolumeUnanswered { ask: 7, .. }));
    assert!(
        reported.is_some() && reported < given_up,
        "the host reads its answer, then stops waiting: {seen:?}"
    );
    player.stop();
}

// covers: C70, C81, C104
#[test]
fn a_level_set_elsewhere_during_the_outage_is_followed_over_ours() {
    for ours in [0.3, 0.0] {
        let mut player = Player::start(Behavior::default());
        player.cut_off(|player| player.session.set_volume(ours).expect("sent"));
        let (_, sent) = player.come_back(0.8, false, false);
        assert!(sent.is_empty(), "{ours}: {sent:?}");
        assert_eq!(player.plays_at(), (0.8, false));
        player.stop();
    }
}

// covers: C70, C81
#[test]
fn a_speaker_that_had_reported_no_level_gets_ours_after_the_outage() {
    let mut player = Player::start(Behavior {
        volume: json!({"muted": false, "controlType": "attenuation"}),
        ..Behavior::default()
    });
    player.cut_off(|player| player.session.set_volume(0.3).expect("sent"));
    let (_, sent) = player.come_back(0.8, false, false);
    assert_eq!(levels(&sent), [0.3], "{sent:?}");
    player.stop();
}

// covers: C70, C81
#[test]
fn a_speaker_left_at_an_older_level_of_a_drag_gets_the_last_one() {
    // The device took 0.8 and never the last level: 0.4 is the one it had
    // reported, dragged back to.
    for last in [0.2, 0.4] {
        let mut player = Player::start(Behavior::default());
        player.cut_off(|player| {
            player.session.set_volume(0.8).expect("sent");
            player.run(150);
            player.session.set_volume(last).expect("sent");
        });
        let (_, sent) = player.come_back(0.8, false, false);
        assert_eq!(levels(&sent), [last], "{sent:?}");
        assert_eq!(player.plays_at(), (last, false));
        player.stop();
    }
}

// covers: C70, C81, C104
#[test]
fn a_level_changed_on_the_device_after_ours_is_not_undone_by_an_outage() {
    // A group answers 0.75 with 0.7 and without the request id, so 0.75 stays
    // unanswered; someone then turns the group down to 0.2 on the device.
    for restarted in [false, true] {
        let mut player = Player::start(Behavior::default());
        player.cut_off(|player| {
            player.session.set_volume(0.75).expect("sent");
            player.device.send(report(0.7));
            player.run(100);
            player.device.send(report(0.2));
            player.run(100);
        });
        assert_eq!(player.plays_at(), (0.2, false));
        let (_, sent) = player.come_back(0.2, false, restarted);
        assert!(sent.is_empty(), "restarted {restarted}: {sent:?}");
        assert_eq!(player.plays_at(), (0.2, false));
        player.stop();
    }
}

// covers: C81, C104
#[test]
fn a_louder_relaunch_is_set_back_before_its_load_and_never_reaches_the_host() {
    let mut player = Player::start(Behavior::default());
    let (seen, sent) = player.come_back(0.9, false, true);
    assert!(
        !seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level > 0.5)),
        "read as a change of the own level: {seen:?}"
    );
    assert_eq!(levels(&sent), [0.4], "{sent:?}");
    let order: Vec<String> = player
        .device
        .types()
        .into_iter()
        .filter(|kind| ["LAUNCH", "SET_VOLUME", "LOAD"].contains(&kind.as_str()))
        .collect();
    assert_eq!(order, ["LAUNCH", "LOAD", "LAUNCH", "SET_VOLUME", "LOAD"]);
    player.stop();
}

// covers: C81, C104
#[test]
fn a_second_drop_before_the_answer_keeps_the_level_and_the_mute_of_before_the_first() {
    for restarted_again in [false, true] {
        let mut player = Player::start(Behavior::default());
        player.mute();
        player.device.send(Command::DropOnVolume(restarted_again));
        let (seen, sent) = player.come_back(0.9, false, true);
        player.run(3_000);
        assert!(
            !seen.iter().any(
                |event| matches!(event, SessionEvent::Volume(volume, _) if volume.level > 0.5)
            ),
            "read as a change of the own level: {seen:?}"
        );
        assert_eq!(
            player.plays_at(),
            (0.4, true),
            "restarted again {restarted_again}: {sent:?}"
        );
        player.stop();
    }
}

// covers: C70, C81
#[test]
fn a_mute_the_speaker_never_got_is_sent_again_after_the_outage() {
    for restarted in [false, true] {
        let mut player = Player::start(Behavior::default());
        player.cut_off(|player| player.session.set_muted(true).expect("sent"));
        let (_, sent) = player.come_back(0.4, false, restarted);
        assert_eq!(
            player.plays_at(),
            (0.4, true),
            "restarted {restarted}: {sent:?}"
        );
        player.stop();
    }
}

// covers: C70, C81
#[test]
fn an_unmute_the_speaker_never_got_is_sent_again_after_the_outage() {
    for restarted in [false, true] {
        let mut player = Player::start(Behavior::default());
        player.mute();
        player.cut_off(|player| player.session.set_muted(false).expect("sent"));
        let (_, sent) = player.come_back(0.4, true, restarted);
        assert_eq!(
            player.plays_at(),
            (0.4, false),
            "restarted {restarted}: {sent:?}"
        );
        assert!(
            !sent.iter().any(|volume| volume["muted"] == json!(true)),
            "{sent:?}"
        );
        player.stop();
    }
}

// covers: C70, C81
#[test]
fn a_mute_taken_back_before_the_outage_leaves_the_speaker_playing() {
    // The mute arrived, the unmute after it did not.
    let mut player = Player::start(Behavior::default());
    player.cut_off(|player| {
        player.session.set_muted(true).expect("sent");
        player.session.set_muted(false).expect("sent");
    });
    let (_, sent) = player.come_back(0.4, true, false);
    assert_eq!(player.plays_at(), (0.4, false), "{sent:?}");
    player.stop();
}
