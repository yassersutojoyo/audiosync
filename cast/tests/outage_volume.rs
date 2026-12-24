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
use audiosync_cast::message::{CastMessage, NS_RECEIVER, PLATFORM};
use audiosync_cast::session::{CastSession, SessionConfig, SessionEvent};
use audiosync_cast::status::ControlType;
use common::{Behavior, Command, FakeDevice, OnLoad, json_message, media_status};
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

/// A status the device sends on its own, unmuted at `level`.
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

/// The type and payload of every message the device got.
fn received(log: &Mutex<Vec<CastMessage>>) -> Vec<(String, Value)> {
    log.lock()
        .expect("log")
        .iter()
        .filter_map(|message| message.json_payload().ok())
        .map(|payload| {
            let kind = payload["type"].as_str().unwrap_or("").to_owned();
            (kind, Value::Object(payload))
        })
        .collect()
}

// covers: C81, C104
#[test]
fn a_tv_that_comes_up_louder_while_it_loads_is_set_back_before_it_plays() {
    // The user has 0.3; the TV's level when it answers again, the one its
    // sound comes up with once the stream loads, if it says another then, how
    // it answers the LOAD, and whether the channel drops once more before that.
    let mut wrong = Vec::new();
    let late = OnLoad::ReplyLate(Duration::from_millis(500));
    for (back_at, comes_up_at, on_load, drops_again) in [
        (0.6, None, OnLoad::NeverPlay, false),
        (1.0, None, OnLoad::NeverPlay, false),
        (0.3, Some(1.0), OnLoad::NeverPlay, false),
        (0.6, Some(0.6), OnLoad::NeverPlay, false),
        (0.6, Some(1.0), OnLoad::NeverPlay, false),
        (0.2, Some(0.6), OnLoad::NeverPlay, false),
        (0.6, Some(1.0), late, false),
        (0.6, Some(1.0), OnLoad::NeverPlay, true),
    ] {
        let case = format!("back at {back_at}, then {comes_up_at:?}, {on_load:?}, {drops_again}");
        let mut player = Player::start(Behavior {
            on_load,
            load_script: vec![OnLoad::Play],
            ..Behavior::default()
        });
        player.session.set_volume(0.3).expect("sent");
        player.run(300);
        let (log, commands) = (Arc::clone(&player.device.log), player.device.commands());
        let tv = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(20);
            let count = |wanted: &str| {
                let kinds = received(&log);
                kinds.iter().filter(|(kind, _)| kind == wanted).count()
            };
            let wait_for = |wanted: &str, times: usize| {
                while count(wanted) < times {
                    assert!(Instant::now() < until, "no {wanted} {times}");
                    thread::sleep(Duration::from_millis(5));
                }
                thread::sleep(Duration::from_millis(300));
            };
            wait_for("LOAD", 2);
            if drops_again {
                let connects = count("CONNECT");
                let _ = commands.send(Command::Buffering(true));
                let _ = commands.send(Command::DropConnection);
                // One to the platform, one to the app.
                wait_for("CONNECT", connects + 2);
            }
            if let Some(level) = comes_up_at {
                let _ = commands.send(Command::SetVolume(level, false));
                let _ = commands.send(report(level));
            }
            thread::sleep(Duration::from_millis(700));
            // The latest of what the TV set itself and what it was sent since.
            let set_itself = comes_up_at.map_or("LAUNCH", |_| "LOAD");
            let first_heard = received(&log)
                .iter()
                .rev()
                .take_while(|(kind, _)| kind != set_itself)
                .find_map(|(_, payload)| payload["volume"]["level"].as_f64())
                .unwrap_or(comes_up_at.unwrap_or(back_at));
            let playing = media_status("transport-2", 0, count("LOAD") as i64, "PLAYING", None);
            let _ = commands.send(Command::Buffering(false));
            let _ = commands.send(Command::Send(playing));
            first_heard
        });
        let (seen, _) = player.come_back(back_at, false, true);
        let first_heard = tv.join().expect("the TV");
        let slider = player.plays_at().0;
        let shown_louder = seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if volume.level > 0.3));
        if first_heard != 0.3 || slider != 0.3 || shown_louder {
            wrong.push(format!(
                "{case}: first heard at {first_heard}, slider {slider}"
            ));
        }

        // Once it plays, a level set on the TV is the user's.
        let sent = player.volumes().len();
        player.device.send(Command::SetVolume(0.7, false));
        player.device.send(report(0.7));
        player.run(300);
        assert_eq!(player.plays_at(), (0.7, false));
        assert_eq!(player.volumes().len(), sent, "nothing sent back");
        player.stop();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C81, C104
#[test]
fn a_tv_that_fades_itself_up_while_it_loads_is_set_back_at_every_step() {
    let mut player = Player::start(Behavior {
        on_load: OnLoad::NeverPlay,
        load_script: vec![OnLoad::Play],
        ..Behavior::default()
    });
    let (log, commands) = (Arc::clone(&player.device.log), player.device.commands());
    let tv = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        let count = |wanted: &str| {
            let kinds = received(&log);
            kinds.iter().filter(|(kind, _)| kind == wanted).count()
        };
        while count("LOAD") < 2 {
            assert!(Instant::now() < until, "no second LOAD");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(300));
        // It reads nothing from the first of these steps until a while after the
        // second, which it so reports with the level sent back still on its way.
        for command in [
            Command::SetVolume(0.6, false),
            report(0.6),
            Command::Pause(Duration::from_millis(200)),
            Command::SetVolume(0.8, false),
            report(0.8),
            Command::Pause(Duration::from_millis(200)),
        ] {
            let _ = commands.send(command);
        }
        thread::sleep(Duration::from_millis(800));
        let set_back = count("SET_VOLUME");
        let _ = commands.send(Command::SetVolume(1.0, false));
        let _ = commands.send(report(1.0));
        thread::sleep(Duration::from_millis(500));
        let last_step_stays = count("SET_VOLUME") == set_back;
        let playing = media_status("transport-2", 0, 2, "PLAYING", None);
        let _ = commands.send(Command::Send(playing));
        (set_back, last_step_stays)
    });
    let (seen, sent) = player.come_back(0.4, false, true);
    let (set_back, last_step_stays) = tv.join().expect("the TV");
    let shown: Vec<f64> = seen
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Volume(volume, _) if volume.level > 0.4 => Some(volume.level),
            _ => None,
        })
        .collect();
    assert!(
        set_back > 0 && !last_step_stays && shown.is_empty(),
        "set back {set_back} times, plays at 1.0: {last_step_stays}, shown: {shown:?}, {sent:?}"
    );
    assert_eq!(player.plays_at(), (0.4, false));
    player.stop();
}

// covers: C70, C81
#[test]
fn a_muted_tv_that_unmutes_itself_while_it_loads_is_muted_again_before_it_plays() {
    // Whether the muted TV comes back muted, and the level it unmutes itself at.
    let mut wrong = Vec::new();
    for (back_muted, level) in [(true, 0.4), (false, 0.4), (true, 1.0)] {
        let mut player = Player::start(Behavior {
            on_load: OnLoad::NeverPlay,
            load_script: vec![OnLoad::Play],
            ..Behavior::default()
        });
        player.mute();
        let (log, commands) = (Arc::clone(&player.device.log), player.device.commands());
        let tv = thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(20);
            let loads = || {
                let got = received(&log);
                got.iter().filter(|(kind, _)| kind == "LOAD").count()
            };
            while loads() < 2 {
                assert!(Instant::now() < until, "no second LOAD");
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(300));
            let before = received(&log).len();
            let _ = commands.send(Command::SetVolume(level, false));
            let _ = commands.send(report(level));
            thread::sleep(Duration::from_millis(700));
            let muted_again = received(&log)[before..]
                .iter()
                .any(|(_, payload)| payload["volume"]["muted"] == json!(true));
            let playing = media_status("transport-2", 0, 2, "PLAYING", None);
            let _ = commands.send(Command::Send(playing));
            muted_again
        });
        let (seen, sent) = player.come_back(0.4, back_muted, true);
        let muted_again = tv.join().expect("the TV");
        let shown_unmuted = seen
            .iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _) if !volume.muted));
        let plays_at = player.plays_at();
        if !muted_again || shown_unmuted || plays_at != (0.4, true) {
            wrong.push(format!(
                "back muted {back_muted}, unmutes at {level}: muted again {muted_again}, \
                 shown unmuted {shown_unmuted}, plays at {plays_at:?}, sent {sent:?}"
            ));
        }

        // Once it plays, an unmute on the TV is the user's.
        let sent = player.volumes().len();
        player.device.send(Command::SetVolume(0.4, false));
        player.device.send(report(0.4));
        player.run(300);
        assert_eq!(player.plays_at(), (0.4, false));
        assert_eq!(player.volumes().len(), sent, "nothing sent back");
        player.stop();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C81
#[test]
fn a_level_reported_with_ours_on_its_way_is_not_the_one_held_after_another_drop() {
    let mut player = Player::start(Behavior {
        load_script: vec![OnLoad::Play, OnLoad::NeverPlay],
        ..Behavior::default()
    });
    let (log, commands) = (Arc::clone(&player.device.log), player.device.commands());
    let tv = thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(20);
        let loads = || {
            let kinds = received(&log);
            kinds.iter().filter(|(kind, _)| kind == "LOAD").count()
        };
        while loads() < 2 {
            assert!(Instant::now() < until, "no second LOAD");
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(300));
        // It drops without having read the level sent back against the 1.0.
        for command in [
            Command::SetVolume(1.0, false),
            report(1.0),
            Command::Pause(Duration::from_millis(200)),
            Command::SetVolume(0.6, false),
            report(0.6),
            Command::Pause(Duration::from_millis(200)),
            Command::DropConnection,
        ] {
            let _ = commands.send(command);
        }
    });
    player.come_back(0.4, false, true);
    tv.join().expect("the TV");
    assert_eq!(player.plays_at(), (0.4, false));
    player.stop();
}

// covers: C68, C81
#[test]
fn a_tv_back_louder_with_a_fixed_volume_shows_its_own_level() {
    let mut player = Player::start(Behavior::default());
    player.device.send(Command::FixVolume);
    let (seen, sent) = player.come_back(1.0, false, true);
    assert!(sent.is_empty(), "{sent:?}");
    assert!(
        seen.iter()
            .any(|event| matches!(event, SessionEvent::Volume(volume, _)
            if volume.level == 1.0 && volume.control_type == ControlType::Fixed)),
        "{seen:?}"
    );
    player.stop();
}

// covers: C70, C81
#[test]
fn a_level_set_on_the_tv_during_an_outage_after_its_relaunch_stays() {
    let mut player = Player::start(Behavior::default());
    player.come_back(0.4, false, true);
    let (_, sent) = player.come_back(0.7, false, false);
    assert!(sent.is_empty(), "{sent:?}");
    assert_eq!(player.plays_at(), (0.7, false));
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
