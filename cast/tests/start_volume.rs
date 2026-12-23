//! The level a device's first sound comes at when the user switches it on:
//! the `LAUNCH` may wake a TV that comes up louder than its user left it.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use audiosync_cast::audio::{AudioWriter, audio_ring};
use audiosync_cast::discovery::DeviceId;
use audiosync_cast::host::{CastHost, CastTarget, CommandError, DeviceMemory, HostEvent};
use audiosync_cast::media::{Metadata, VolumeError};
use audiosync_cast::message::NS_RECEIVER;
use audiosync_cast::session::SessionEvent;
use audiosync_cast::status::{ControlType, DeviceVolume};
use common::waking_tv::WakingTv;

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
        while !flag.load(Ordering::SeqCst) {
            writer.write_i16(&[9i16; 960]);
            thread::sleep(Duration::from_millis(10));
        }
    });
    Feed {
        stop,
        thread: Some(thread),
    }
}

/// Lets what the TV or the user just did reach the other side.
fn pause() {
    thread::sleep(Duration::from_millis(250));
}

/// A TV the user switched on in the app, its session not playing yet.
struct Start {
    tv: WakingTv,
    host: CastHost,
    /// Every volume the app was told, in order.
    told: Vec<DeviceVolume>,
    /// What the device can't do, as the app was told.
    refused: Vec<CommandError>,
    _feed: Feed,
}

impl Start {
    /// `user` is the level the app has for the TV, which sleeps at `asleep`.
    fn new(user: Option<f64>, asleep: f64, control: &'static str) -> Start {
        let tv = WakingTv::asleep_at(asleep, control);
        let mut host = CastHost::new(DeviceMemory::default()).expect("worker");
        let (writer, reader) = audio_ring(48_000);
        let target = CastTarget {
            id: DeviceId([0xA1; 16]),
            addresses: vec![tv.device.address],
            group: None,
            records: None,
        };
        host.start(target, 48_000, Metadata::default(), reader)
            .expect("starts");
        if let Some(level) = user {
            host.set_volume(level);
        }
        Start {
            tv,
            host,
            told: Vec::new(),
            refused: Vec::new(),
            _feed: feed(writer),
        }
    }

    /// The level of the TV's first sound, once the app says it plays.
    fn first_sound(&mut self) -> f64 {
        pause();
        let heard_at = self.tv.plays();
        let until = Instant::now() + Duration::from_secs(10);
        while !self.listen() {
            assert!(Instant::now() < until, "never started");
            thread::sleep(Duration::from_millis(10));
        }
        pause();
        self.listen();
        heard_at
    }

    /// Takes in what the app is told; true once that is the start.
    fn listen(&mut self) -> bool {
        let mut started = false;
        while let Some(event) = self.host.poll_event() {
            match event {
                HostEvent::Started { .. } => started = true,
                HostEvent::Session {
                    event: SessionEvent::Volume(volume, _),
                    ..
                } => self.told.push(volume),
                HostEvent::CommandFailed { error, .. } => self.refused.push(error),
                HostEvent::Ended { .. } => panic!("{event:?}"),
                _ => {}
            }
        }
        started
    }

    fn slider(&self) -> Option<f64> {
        self.told.last().map(|volume| volume.level)
    }

    /// Every mute and unmute the TV was sent, in order.
    fn mutes(&self) -> Vec<bool> {
        let sent = self.tv.device.payloads(NS_RECEIVER, "SET_VOLUME");
        sent.iter()
            .filter_map(|payload| payload["volume"]["muted"].as_bool())
            .collect()
    }

    fn sent(&self) -> usize {
        let types = self.tv.device.types();
        types.iter().filter(|kind| *kind == "SET_VOLUME").count()
    }

    fn stop(mut self) {
        assert!(self.host.shutdown());
        self.tv.device.join();
    }
}

type Script = fn(&mut WakingTv);

// covers: C104, C105
#[test]
fn a_tv_that_wakes_at_another_level_is_first_heard_at_the_users() {
    let louder: Script = |tv| {
        tv.wakes_at(1.0);
        tv.answers_load();
    };
    let quieter: Script = |tv| {
        tv.wakes_at(0.2);
        tv.answers_load();
    };
    let late_and_twice: Script = |tv| {
        tv.wakes_at(0.4);
        tv.answers_load();
        pause();
        tv.goes_to(0.7);
        pause();
        tv.goes_to(1.0);
    };
    let before_the_reply: Script = |tv| {
        tv.wakes_at(1.0);
        tv.asked("LOAD");
        pause();
        tv.goes_to(1.0);
        pause();
        tv.answers_load();
    };
    let buffering: Script = |tv| {
        tv.wakes_at(0.3);
        tv.answers_load();
        pause();
        tv.goes_to(1.0);
    };
    let mut wrong = Vec::new();
    for (name, user, asleep, script) in [
        ("wakes louder", Some(0.4), 0.4, louder),
        ("wakes louder from a lower level", Some(0.4), 0.2, louder),
        ("wakes quieter", Some(0.4), 0.4, quieter),
        (
            "rises twice while it buffers",
            Some(0.4),
            0.4,
            late_and_twice,
        ),
        (
            "rises again before it answers the LOAD",
            Some(0.4),
            0.4,
            before_the_reply,
        ),
        ("wakes louder, no level kept", None, 0.3, louder),
        (
            "rises while it buffers, no level kept",
            None,
            0.3,
            buffering,
        ),
    ] {
        let users = user.unwrap_or(asleep);
        let mut start = Start::new(user, asleep, "attenuation");
        script(&mut start.tv);
        let heard_at = start.first_sound();
        let told: Vec<f64> = start.told.iter().map(|volume| volume.level).collect();
        let measured =
            format!("{name}: the user's {users}, first heard at {heard_at}, told {told:?}");
        if heard_at != users
            || start.slider() != Some(users)
            || told.iter().any(|level| *level > users)
        {
            wrong.push(measured);
        }

        // Once it plays, its remote is the user's.
        let sent = start.sent();
        start.tv.goes_to(0.7);
        pause();
        start.listen();
        assert_eq!(start.slider(), Some(0.7), "{name}");
        assert_eq!(start.sent(), sent, "{name}: something was sent back");
        start.stop();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C104, C105
#[test]
fn a_level_the_user_sets_while_the_tv_starts_is_the_one_first_heard() {
    let mut wrong = Vec::new();
    for (to, while_it_sleeps) in [(0.2, false), (0.6, false), (0.2, true), (0.6, true)] {
        let mut start = Start::new(Some(0.4), 0.4, "attenuation");
        if while_it_sleeps {
            start.tv.asked("LAUNCH");
            start.host.set_volume(to);
        }
        start.tv.wakes_at(1.0);
        start.tv.answers_load();
        pause();
        if !while_it_sleeps {
            start.host.set_volume(to);
            pause();
        }
        start.tv.goes_to(1.0);
        let heard_at = start.first_sound();
        let slider = start.slider();
        let measured = format!(
            "0.4 to {to}, asleep {while_it_sleeps}: first heard at {heard_at}, slider {slider:?}"
        );
        if heard_at != to || slider != Some(to) {
            wrong.push(measured);
        }
        start.stop();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C70, C105
#[test]
fn a_mute_the_user_sets_while_the_tv_starts_silences_its_first_sound() {
    let mut wrong = Vec::new();
    for (clicked_after, taken_back) in [
        ("LAUNCH", false),
        ("LOAD", false),
        ("its reply", false),
        ("LAUNCH", true),
        ("its reply", true),
    ] {
        let mut start = Start::new(Some(0.4), 0.4, "attenuation");
        start.tv.asked("LAUNCH");
        let user = |start: &Start| {
            start.host.set_muted(true);
            if taken_back {
                pause();
                start.host.set_muted(false);
            }
            pause();
        };
        if clicked_after == "LAUNCH" {
            user(&start);
        }
        start.tv.wakes_at(0.4);
        start.tv.asked("LOAD");
        if clicked_after == "LOAD" {
            user(&start);
        }
        start.tv.answers_load();
        pause();
        if clicked_after == "its reply" {
            user(&start);
        }
        let muted = start.tv.is_muted();
        let sent = start.mutes();
        start.first_sound();
        let shown = start.told.last().is_some_and(|volume| volume.muted);
        let after = start.mutes();
        if muted == taken_back || shown == taken_back || after != sent {
            wrong.push(format!(
                "after {clicked_after}, taken back {taken_back}: first sound muted {muted}, \
                 shown muted {shown}, sent {sent:?}, once it plays {after:?}"
            ));
        }
        start.stop();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// covers: C68, C70, C105
#[test]
fn a_mute_clicked_while_a_tv_with_a_fixed_volume_starts_is_refused_and_never_sent() {
    let mut start = Start::new(Some(0.4), 0.4, "fixed");
    start.tv.asked("LAUNCH");
    start.host.set_muted(true);
    start.tv.wakes_at(0.4);
    start.tv.answers_load();
    start.first_sound();
    assert!(start.mutes().is_empty(), "{:?}", start.mutes());
    assert!(
        matches!(
            start.refused[..],
            [CommandError::Volume(VolumeError::Fixed)]
        ),
        "{:?}",
        start.refused
    );
    assert!(start.told.iter().all(|volume| !volume.muted));
    start.stop();
}

// covers: C70, C105
#[test]
fn a_tv_muted_while_it_starts_that_unmutes_itself_is_muted_again_before_it_plays() {
    let mut start = Start::new(Some(0.4), 0.4, "attenuation");
    start.tv.asked("LAUNCH");
    start.host.set_muted(true);
    start.tv.wakes_at(0.4);
    start.tv.answers_load();
    for _ in 0..2 {
        pause();
        start.tv.unmutes();
    }
    pause();
    assert!(start.tv.is_muted(), "first heard: {:?}", start.mutes());
    start.first_sound();
    assert!(
        start.told.iter().all(|volume| volume.muted),
        "{:?}",
        start.told
    );

    // Once it plays, its remote is the user's.
    let sent = start.sent();
    start.tv.unmutes();
    pause();
    start.listen();
    assert!(start.told.last().is_some_and(|volume| !volume.muted));
    assert_eq!(start.sent(), sent, "something was sent back");
    start.stop();
}

// covers: C68, C105
#[test]
fn a_tv_muted_on_its_row_that_wakes_unmuted_is_never_heard() {
    for (control, muted) in [("attenuation", true), ("fixed", false)] {
        let mut start = Start::new(Some(0.4), 0.4, control);
        start.host.set_muted(true);
        start.tv.wakes_at(0.4);
        start.tv.answers_load();
        pause();
        let sent = start.mutes();
        start.first_sound();
        let expected = if muted { vec![true] } else { Vec::new() };
        assert_eq!(sent, expected, "{control}: sent before its first sound");
        let shown = start.told.last().is_some_and(|volume| volume.muted);
        assert_eq!(shown, muted, "{control}: what its row shows");
        start.stop();
    }
}

// covers: C104, C105
#[test]
fn a_tv_without_a_level_kept_that_wakes_quieter_is_followed() {
    let mut start = Start::new(None, 0.5, "attenuation");
    start.tv.wakes_at(0.2);
    start.tv.answers_load();
    assert_eq!(start.first_sound(), 0.2);
    assert_eq!(start.slider(), Some(0.2));
    assert_eq!(start.sent(), 0);
    start.stop();
}

// covers: C68, C105
#[test]
fn a_tv_with_a_fixed_volume_that_wakes_louder_shows_the_level_it_plays() {
    for asleep in ["fixed", "attenuation"] {
        let mut start = Start::new(Some(0.4), 0.3, asleep);
        start.tv.control = "fixed";
        start.tv.wakes_at(1.0);
        start.tv.answers_load();
        assert_eq!(start.first_sound(), 1.0, "asleep {asleep}");
        let shown = start.told.last().expect("a volume");
        assert_eq!(
            (shown.level, &shown.control_type),
            (1.0, &ControlType::Fixed),
            "asleep {asleep}"
        );
        assert_eq!(start.sent(), 0, "asleep {asleep}");
        start.stop();
    }
}
