//! Where an output's own volume ends after a kill, the same steps on any
//! version: found at 0.9, played at 0.5, killed, turned to 0.2 by the user.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;
use audiosync_airplay::error::ErrorKind;
use audiosync_airplay::sender::SpeakerState;
use audiosync_core::policy::speakers::SpeakerKey;

use crate::adapter::AudioAdapter;
use crate::audio::airplay::tests::{APPLE_TV_TXT, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::app_output::{AppRecord, AppRecordStore};
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN};
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared};
use crate::audio::default_output::{Candidate, DefaultEndpoints, Record, RecordStore, Role};
use crate::audio::mock::{MockBackend, SENT};
use crate::audio::test_cells::SyncRefCell;
use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
use crate::debug_log::{DebugLog, FILE_NAME, test_dir};
use crate::settings::{self, DefaultRecordFile, SettingsFile};
use crate::ui_model::Backend;

const HEADSET: &str = "{0.0.0.00000000}.headset";

type App = AudioAdapter<MockBackend>;

fn launch(path: &Path, fake: &Shared<Fake>, levels: [f32; 2], here: &[&str]) -> App {
    let mut audio = MockBackend::empty();
    for (id, level) in [SPEAKERS, HEADSET].into_iter().zip(levels) {
        if here.contains(&id) {
            audio.connect_output_as(id, id, OutputKind::BuiltIn);
            audio.set_output_level(id, level);
        }
    }
    audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    let console = fake.0.borrow().console.clone();
    if let Some(console) = console {
        audio.set_default_output(&console);
    }
    let records = DefaultRecordFile(Some(path.to_owned()));
    audio.set_default_switch(Box::new(fake.clone()), Box::new(records));
    let file = SettingsFile::at(path.to_owned());
    let mut app =
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
    polls(&mut app, 2);
    app
}

fn polls(app: &mut App, count: u32) {
    for at in 0..count {
        app.audio_mut().hold_ui_loop(Duration::from_millis(500));
        if at % 3 == 0 {
            app.audio_mut().default_checked = None;
        }
        app.poll();
        show_default(app);
        trace(app, "poll 500 ms");
    }
}

fn level(app: &mut App, id: &str) -> f32 {
    let read = app.audio_mut().driver_mut().endpoint_volume(id);
    read.map_or(-1.0, |volume| volume.level)
}

fn turn(app: &mut App, id: &str, to: f32) {
    app.audio_mut().set_output_level(id, to);
    polls(app, 1);
}

fn play(app: &mut App, id: &str) {
    app.set_speaker_enabled(&format!("lc:{id}"), true);
    if app.audio_mut().running_source().is_none() {
        app.set_running(true);
    }
    polls(app, 4);
}

/// What the app did as it was dropped here is undone.
fn kill(mut app: App, path: &Path, fake: &Shared<Fake>, id: &str) -> f32 {
    polls(&mut app, 2);
    let left = level(&mut app, id);
    let file = std::fs::read(path).expect("saved");
    let (console, multimedia) = {
        let fake = fake.0.borrow();
        (fake.console.clone(), fake.multimedia.clone())
    };
    drop(app);
    std::fs::write(path, file).expect("as the kill left it");
    let mut fake = fake.0.borrow_mut();
    fake.console = console;
    fake.multimedia = multimedia;
    left
}

fn unplug(app: &mut App, fake: &Shared<Fake>, id: &str) -> Candidate {
    app.audio_mut().disconnect_output(id);
    let mut fake = fake.0.borrow_mut();
    let at = fake.endpoints.iter().position(|one| one.id == id);
    let gone = fake.endpoints.remove(at.expect("it was there"));
    let next = [SPEAKERS, HEADSET].into_iter().find(|one| *one != id);
    for role in 0..2 {
        let role = if role == 0 {
            &mut fake.console
        } else {
            &mut fake.multimedia
        };
        if role.as_deref() == Some(id) {
            *role = next.map(str::to_owned);
        }
    }
    gone
}

fn plug(app: &mut App, fake: &Shared<Fake>, gone: Candidate, level: f32) {
    let id = gone.id.clone();
    fake.0.borrow_mut().endpoints.push(gone);
    app.audio_mut()
        .connect_output_as(&id, &id, OutputKind::BuiltIn);
    app.audio_mut().set_output_level(&id, level);
    polls(app, 1);
}

/// Unplugged while it plays and turned down once it is back, with or without
/// a quit in between; no kill.
fn end_unplugged(id: &str, quits: bool, dir: &Path) -> Vec<f32> {
    let path = dir.join(settings::FILE_NAME);
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let both = [SPEAKERS, HEADSET];
    let mut app = launch(&path, &fake, [0.9, 0.9], &both);
    play(&mut app, id);
    turn(&mut app, id, 0.5);
    let left = level(&mut app, id);
    let gone = unplug(&mut app, &fake, id);
    polls(&mut app, 4);
    if quits {
        app.shut_down();
        drop(app);
        let here: Vec<&str> = both.into_iter().filter(|one| *one != id).collect();
        app = launch(&path, &fake, [0.9, 0.9], &here);
    } else {
        app.set_running(false);
        polls(&mut app, 20);
    }
    plug(&mut app, &fake, gone, left);
    let back = level(&mut app, id);
    turn(&mut app, id, 0.2);
    play(&mut app, id);
    let playing = level(&mut app, id);
    app.set_running(false);
    polls(&mut app, 20);
    let stopped = level(&mut app, id);
    app.shut_down();
    vec![left, back, playing, stopped, level(&mut app, id)]
}

fn end(id: &str, scene: &str, dir: &Path) -> Vec<f32> {
    let path = dir.join(settings::FILE_NAME);
    let aside = dir.join("held");
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let both = [SPEAKERS, HEADSET];
    let mut app = launch(&path, &fake, [0.9, 0.9], &both);
    play(&mut app, id);
    turn(&mut app, id, 0.5);
    let killed = kill(app, &path, &fake, id);
    let levels = both.map(|one| if one == id { killed } else { 0.9 });
    let held = scene != "unplugged at the launch";
    if held {
        std::fs::rename(&path, &aside).expect("moved away");
        std::fs::create_dir(&path).expect("a folder stands in its place");
    }
    let here: Vec<&str> = both.into_iter().filter(|one| held || *one != id).collect();
    let mut app = launch(&path, &fake, levels, &here);
    let free = |app: &mut App| {
        std::fs::remove_dir(&path).expect("the folder is removed");
        std::fs::rename(&aside, &path).expect("moved back");
        polls(app, 2 * KEEP_ASIDE_RETRY_POLLS);
    };
    match scene {
        "read while it plays" => {
            turn(&mut app, id, 0.2);
            play(&mut app, id);
            free(&mut app);
        }
        "read before it plays" => {
            turn(&mut app, id, 0.2);
            free(&mut app);
            play(&mut app, id);
        }
        "read, then turned" => {
            free(&mut app);
            turn(&mut app, id, 0.2);
            play(&mut app, id);
        }
        _ => {
            app.audio_mut()
                .connect_output_as(id, id, OutputKind::BuiltIn);
            app.audio_mut().set_output_level(id, killed);
            polls(&mut app, 1);
            turn(&mut app, id, 0.2);
            play(&mut app, id);
        }
    }
    let playing = level(&mut app, id);
    app.set_running(false);
    polls(&mut app, 20);
    let stopped = level(&mut app, id);
    app.shut_down();
    vec![killed, playing, stopped, level(&mut app, id)]
}

#[test]
fn where_a_volume_ends_after_a_kill() {
    let version = env!("CARGO_PKG_VERSION");
    for id in [SPEAKERS, HEADSET] {
        for scene in [
            "read while it plays",
            "read before it plays",
            "read, then turned",
            "unplugged at the launch",
        ] {
            let dir = test_dir(&format!(
                "level-{}-{}",
                id.len(),
                scene.replace([' ', ','], "-")
            ));
            let levels = end(id, scene, &dir);
            println!("LEVEL {version} {id}, {scene}: killed, playing, stopped, quit {levels:?}");
            let _ = std::fs::remove_dir_all(dir);
        }
        for quits in [true, false] {
            let dir = test_dir(&format!("level-{}-{quits}", id.len()));
            let levels = end_unplugged(id, quits, &dir);
            println!(
                "LEVEL {version} {id}, unplugged while it plays, quit {quits}: \
                 left, back, playing, stopped, quit {levels:?}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

const DESK: &str = "{0.0.0.00000000}.desk";
const DESK_MOVED: &str = "{0.0.0.00000000}.desk-moved";
const DESK_THIRD: &str = "{0.0.0.00000000}.desk-third";

#[derive(Clone, Copy, Debug)]
enum Do {
    On(&'static str),
    Off(&'static str),
    Start,
    Stop,
    HoldFades,
    FadesEnd,
    Default(&'static str),
    Unplug(&'static str),
    Heard,
    Master(f64),
    Polls(u32),
    /// Polls with the fades' clock at this many ms since the stop.
    PollsAt(u32, u64),
}

/// The default output after each step: whether the computer plays there by
/// itself, and at what volume.
fn follow(name: &str, linux: bool, steps: &[Do]) {
    let version = env!("CARGO_PKG_VERSION");
    let dir = test_dir(&format!(
        "default-{}-{linux}",
        name.replace([' ', ','], "-")
    ));
    let path = dir.join(settings::FILE_NAME);
    let calls = Calls::default();
    let mut fake = Fake::new(&calls);
    let desk = Candidate {
        id: DESK.to_owned(),
        ..fake.endpoints[1].clone()
    };
    fake.endpoints.push(desk);
    let fake = Shared(Arc::new(SyncRefCell::new(fake)));
    let mut audio = MockBackend::empty();
    for (id, level) in [(SPEAKERS, 0.3), (HEADSET, 0.6), (DESK, 0.4)] {
        audio.connect_output_as(id, id, OutputKind::BuiltIn);
        audio.set_output_level(id, level);
    }
    audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    audio.set_default_output(SPEAKERS);
    if linux {
        audio.hold_out_default_sink();
    }
    let records = DefaultRecordFile(Some(path.clone()));
    audio.set_default_switch(Box::new(fake.clone()), Box::new(records));
    let sender = FakeAirPlay::new();
    let den = device(1, "Den", OPEN_TXT);
    sender.appear(&den);
    audio.set_airplay(sender.link(), None);
    let cast = FakeCast::default();
    let port = audiosync_cast::discovery::DEVICE_PORT;
    cast.announce(KITCHEN, "Kitchen", port);
    audio.set_cast(cast.link());
    let file = SettingsFile::at(path.clone());
    let mut app =
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
    polls(&mut app, 2);
    let key = |id: &str| match id {
        "den" => SpeakerKey::AirPlay(id_of(&den)).to_string(),
        "kitchen" => SpeakerKey::Cast(KITCHEN.to_owned()).to_string(),
        id => SpeakerKey::Local(id.to_owned()).to_string(),
    };
    app.set_speaker_enabled(&key(SPEAKERS), false);
    polls(&mut app, 2);
    for step in steps {
        match *step {
            Do::On(id) => app.set_speaker_enabled(&key(id), true),
            Do::Off(id) => app.set_speaker_enabled(&key(id), false),
            Do::Start => app.set_running(true),
            Do::Stop => app.set_running(false),
            Do::HoldFades => app.audio_mut().driver().hold_fades(true),
            Do::FadesEnd => app.audio_mut().driver().hold_fades(false),
            Do::Master(to) => Backend::set_master_volume(&mut app, to),
            Do::Polls(count) => polls(&mut app, count),
            Do::PollsAt(count, ms) => {
                for _ in 0..count {
                    let since = Instant::now() - Duration::from_millis(ms);
                    for entry in &mut app.audio_mut().retiring {
                        entry.since = since;
                    }
                    polls(&mut app, 1);
                }
            }
            Do::Heard => {
                sender.state(&den, SpeakerState::Playing);
                polls(&mut app, 8);
            }
            Do::Default(id) => {
                {
                    let mut fake = fake.0.borrow_mut();
                    fake.console = Some(id.to_owned());
                    fake.multimedia = Some(id.to_owned());
                }
                app.audio_mut().set_default_output(id);
                polls(&mut app, 1);
            }
            Do::Unplug(id) => {
                app.audio_mut().disconnect_output(id);
                {
                    let mut fake = fake.0.borrow_mut();
                    fake.endpoints.retain(|one| one.id != id);
                    let next = fake.endpoints[0].id.clone();
                    if fake.console.as_deref() == Some(id) {
                        fake.console = Some(next.clone());
                    }
                    if fake.multimedia.as_deref() == Some(id) {
                        fake.multimedia = Some(next);
                    }
                }
                polls(&mut app, 1);
            }
        }
        let console = fake.0.borrow().console.clone().unwrap_or_default();
        let volume = if console.is_empty() {
            -1.0
        } else {
            app.audio_mut().set_default_output(&console);
            level(&mut app, &console)
        };
        let audio = app.audio_mut();
        let running = audio.running_source().is_some();
        let holds = audio.default_switch.holds_out_default();
        let playing = audio.playing_ids();
        let feeds = audio.retiring.iter().filter(|entry| entry.feeds).count();
        let why = if audio.next_start.is_some() {
            format!("its stream waits for the last one's fade, {feeds} of them a network feed's")
        } else if let Some(params) = audio.playing_params(HEADSET) {
            format!("plays at gain {}", params.gain)
        } else if audio.policy().settings(HEADSET).enabled {
            "on, not started".to_owned()
        } else {
            "off".to_owned()
        };
        println!("COPY {version} linux {linux}, {name}, {step:?}: headset {why}");
        println!(
            "DEFAULT {version} linux {linux}, {name}, {step:?}: computer plays {} on {console} \
             at {volume}, streaming {running}, holds {holds}, copies on {playing:?}",
            console != CABLE
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn where_the_computer_plays() {
    use Do::*;
    for linux in [false, true] {
        follow(
            "seed 11",
            linux,
            &[
                On("den"),
                Stop,
                On(HEADSET),
                Polls(14),
                Master(0.0),
                Polls(3),
                Master(65.0),
                Polls(1),
                Off(DESK),
                Default(HEADSET),
                On("kitchen"),
                Unplug(HEADSET),
                Polls(1),
                Polls(8),
            ],
        );
        for (name, network) in [
            ("headset out, Den heard", [On("den"), Heard]),
            ("headset out, Den not heard", [On("den"), Polls(4)]),
            ("headset out, Kitchen not heard", [On("kitchen"), Polls(4)]),
        ] {
            let mut steps = vec![On(HEADSET), Polls(4)];
            steps.extend(network);
            steps.extend([Unplug(HEADSET), Polls(1), Polls(8)]);
            follow(name, linux, &steps);
            let mut steps = vec![On(HEADSET), Polls(4)];
            steps.extend(network);
            steps.extend([
                Default(HEADSET),
                Polls(4),
                Unplug(HEADSET),
                Polls(1),
                Polls(8),
            ]);
            follow(&format!("{name}, headset the default"), linux, &steps);
        }
        follow(
            "seed 103",
            linux,
            &[
                On(HEADSET),
                Polls(4),
                Stop,
                Default(DESK),
                Start,
                Polls(1),
                Polls(14),
            ],
        );
        follow(
            "seed 129",
            linux,
            &[
                On(HEADSET),
                Polls(4),
                Default(DESK),
                Stop,
                Start,
                Polls(1),
                Polls(14),
            ],
        );
        for (name, picks_first) in [
            ("seed 103, held fade", false),
            ("seed 129, held fade", true),
        ] {
            let mut steps = vec![On(HEADSET), Polls(4), HoldFades];
            if picks_first {
                steps.extend([Default(DESK), Stop]);
            } else {
                steps.extend([Stop, Default(DESK)]);
            }
            steps.extend([
                Start,
                Polls(1),
                FadesEnd,
                Polls(1),
                Polls(14),
                Stop,
                Polls(8),
                Start,
                Polls(14),
            ]);
            follow(name, linux, &steps);
        }
        for turn in 0..20 {
            for (clock, ms) in [("held at 0 ms", 0), ("held at 100 ms", 100)] {
                let steps = [On("den"), Stop, On(HEADSET), PollsAt(14, ms)];
                follow(
                    &format!("seed 11 copy {turn}, clock {clock}"),
                    linux,
                    &steps,
                );
            }
        }
        follow(
            "seed 129 after the fade",
            linux,
            &[
                On(HEADSET),
                Polls(4),
                Default(DESK),
                Stop,
                Polls(8),
                Start,
                Polls(1),
                Polls(14),
            ],
        );
    }
}

const PORT_2: &str = "{0.0.0.00000000}.headset-port-2";

fn age_fades(app: &mut App, ms: u64) {
    let since = Instant::now() - Duration::from_millis(ms);
    for entry in &mut app.audio_mut().retiring {
        entry.since = since;
    }
}

/// The computer plays alone at 0.30, a speaker goes on there and the user
/// sets 0.60 before the computer gives way; after Stop, one press down.
fn press_after_stop(linux: bool, busy: bool, held: bool, polled: bool, ms: u64) -> Vec<f32> {
    let dir = test_dir(&format!("press-{linux}-{busy}-{held}-{polled}-{ms}"));
    let path = dir.join(settings::FILE_NAME);
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let mut audio = MockBackend::empty();
    for (id, level) in [(SPEAKERS, 0.3), (HEADSET, 0.3)] {
        audio.connect_output_as(id, id, OutputKind::BuiltIn);
        audio.set_output_level(id, level);
    }
    audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
    audio.set_default_output(SPEAKERS);
    if linux {
        audio.hold_out_default_sink();
    }
    let records = DefaultRecordFile(Some(path.clone()));
    audio.set_default_switch(Box::new(fake.clone()), Box::new(records));
    let file = SettingsFile::at(path);
    let mut app =
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
    polls(&mut app, 2);
    app.set_speaker_enabled(&format!("lc:{SPEAKERS}"), false);
    polls(&mut app, 2);
    app.set_running(true);
    polls(&mut app, 4);
    let alone = level(&mut app, SPEAKERS);
    if busy {
        let error = Some(BackendError::DeviceBusy);
        app.audio_mut().fail_output(SPEAKERS, error);
    }
    app.set_speaker_enabled(&format!("lc:{SPEAKERS}"), true);
    let started = app.audio_mut().playing_ids().len() as f32;
    turn(&mut app, SPEAKERS, 0.6);
    app.audio_mut().fail_output(SPEAKERS, None);
    polls(&mut app, 24);
    let plays = app.audio_mut().playing_ids().len() as f32;
    app.audio_mut().driver().hold_fades(held);
    let playing = level(&mut app, SPEAKERS);
    app.set_running(false);
    age_fades(&mut app, ms);
    if polled {
        polls(&mut app, 1);
        age_fades(&mut app, ms);
    }
    let read = level(&mut app, SPEAKERS);
    let pressed = read - 0.0625;
    turn(&mut app, SPEAKERS, pressed);
    app.audio_mut().driver().hold_fades(false);
    age_fades(&mut app, 500);
    polls(&mut app, 20);
    let ended = level(&mut app, SPEAKERS);
    app.shut_down();
    let quit = level(&mut app, SPEAKERS);
    let _ = std::fs::remove_dir_all(dir);
    vec![started, plays, alone, playing, read, pressed, ended, quit]
}

#[test]
fn twin_volume_down_after_a_stop() {
    let version = env!("CARGO_PKG_VERSION");
    for linux in [false, true] {
        for busy in [false, true] {
            for held in [false, true] {
                for polled in [false, true] {
                    for ms in [20, 100, 200, 380, 500] {
                        let levels = press_after_stop(linux, busy, held, polled, ms);
                        println!(
                            "LEVEL {version} press linux {linux}, busy at first {busy}, fade held {held}, \
                             polled first {polled}, {ms} ms: \
                             started, plays, alone, playing, read, pressed, ended, quit {levels:?}"
                        );
                    }
                }
            }
        }
    }
}

/// A headset found at 0.5 plays at 0.10 and comes back in another port.
fn another_port(scene: &str) -> (Vec<f32>, bool) {
    let dir = test_dir(&format!("port-{}", scene.replace([' ', ','], "-")));
    let path = dir.join(settings::FILE_NAME);
    let calls = Calls::default();
    let fake = Shared(Arc::new(SyncRefCell::new(Fake::new(&calls))));
    let both = [SPEAKERS, HEADSET];
    let mut app = launch(&path, &fake, [0.5, 0.5], &both);
    play(&mut app, HEADSET);
    turn(&mut app, HEADSET, 0.1);
    polls(&mut app, 2);
    let mut gone = None;
    if scene == "unplugged while it plays, turned after the move, still running" {
        gone = Some(unplug(&mut app, &fake, HEADSET));
        polls(&mut app, 4);
    }
    if gone.is_none() {
        app.set_running(false);
        polls(&mut app, 20);
    }
    let stopped = level(&mut app, HEADSET);
    let comes_at = match scene {
        "turned before it goes" | "turned before it goes, relaunched" => {
            turn(&mut app, HEADSET, 0.0);
            polls(&mut app, 2);
            0.0
        }
        _ => 0.5,
    };
    let mut gone = gone.unwrap_or_else(|| unplug(&mut app, &fake, HEADSET));
    polls(&mut app, 4);
    if scene.ends_with("relaunched") {
        app.shut_down();
        drop(app);
        app = launch(&path, &fake, [0.5, 0.5], &[SPEAKERS]);
    }
    gone.id = PORT_2.to_owned();
    fake.0.borrow_mut().endpoints.push(gone);
    app.audio_mut()
        .connect_output_as(PORT_2, HEADSET, OutputKind::BuiltIn);
    app.audio_mut().set_output_level(PORT_2, comes_at);
    if scene == "turned before the app looks" {
        app.audio_mut().set_output_level(PORT_2, 0.0);
    }
    polls(&mut app, 4);
    let back = level(&mut app, PORT_2);
    if scene.contains("after the move") {
        turn(&mut app, PORT_2, 0.0);
        polls(&mut app, 2);
    }
    let set = level(&mut app, PORT_2);
    let followed = app.audio_mut().policy().settings(PORT_2).enabled;
    play(&mut app, PORT_2);
    let playing = level(&mut app, PORT_2);
    app.set_running(false);
    polls(&mut app, 20);
    let ended = level(&mut app, PORT_2);
    app.shut_down();
    let quit = level(&mut app, PORT_2);
    let _ = std::fs::remove_dir_all(dir);
    (vec![stopped, back, set, playing, ended, quit], followed)
}

#[test]
fn twin_an_output_in_another_port() {
    let version = env!("CARGO_PKG_VERSION");
    for scene in [
        "turned before it goes",
        "turned before it goes, relaunched",
        "turned before the app looks",
        "turned after the move",
        "turned after the move, relaunched",
        "unplugged while it plays, turned after the move, still running",
    ] {
        let (levels, followed) = another_port(scene);
        println!(
            "LEVEL {version} port, {scene}: settings followed {followed}, \
             stopped, back, set, playing, ended, quit {levels:?}"
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum Act {
    On(&'static str),
    Off(&'static str),
    Start,
    Stop,
    /// The app ends as a kill leaves it; `true`: the next one can't read the file.
    Kill(bool),
    /// Before a poll could save what was last set.
    KillUnsaved(bool),
    /// While a speaker still fades.
    KillFading(bool),
    /// The two calls of the app's own quit: the settings, then the shutdown.
    Quit(bool),
    ReadFile,
    Row(&'static str, f64),
    NewZone(&'static str),
    JoinZone(&'static str),
    ZoneVolume(f64),
    Master(f64),
    Default(&'static str),
    Unplug(&'static str),
    /// The desk comes back under another ID, the default if none was left.
    PlugMoved,
    PlugHeadset,
    DenAway(bool),
    /// Back at the level it left with, and the default when none was left.
    Plug(&'static str),
    PlugMovedQuietly,
    /// Back at another level than it left with.
    PlugAt(&'static str, f32),
    /// Back with a volume that can't be read.
    PlugUnread(&'static str),
    /// The volume key, a sixteenth down from what the default output reads.
    KeyDown,
    /// The desk moves to its other port, which reads this level.
    Port(f32),
    /// The desk moves to this port, which reads what it read last.
    PortTo(&'static str),
    /// Another output of the desk's name, in port 2.
    Another,
    /// The System slider of the output's row.
    Slider(&'static str, f64),
    /// The app is told at once, and nothing else goes on.
    DefaultNow(&'static str),
    Fine(u32),
    Auto(&'static str),
    /// What the outputs read at the launch; the first act of a scene.
    Drawn(f32, f32, f32),
    /// Told to the app at once.
    Told(&'static str, f32),
    /// No time passes.
    UnplugNow(&'static str),
    /// The app is told as the system tells it, and nothing looks.
    UnplugQuietly(&'static str),
    /// Told to the app at its next poll.
    Level(&'static str, f32),
    Busy(&'static str, bool),
    Muted(&'static str),
    /// Its volume can't be read until it is set again.
    Hidden(&'static str),
    HoldFades,
    SavePreset,
    Recall,
    /// The den is out of reach from the next launch on.
    DenFar,
    /// Another network speaker is there, now or from the next launch on;
    /// `asks`: it asks for a code.
    Loft {
        asks: bool,
        now: bool,
    },
    Connects(&'static str),
    /// This output's device doesn't open.
    Shut(&'static str),
    /// It asks for a password only once it is connected to.
    Refuses(&'static str),
    Polls(u32),
}

struct Scene {
    app: Option<App>,
    fake: Shared<Fake>,
    configured: Arc<AtomicBool>,
    calls: Calls,
    path: std::path::PathBuf,
    linux: bool,
    levels: [(&'static str, f32); 3],
    here: Vec<&'static str>,
    sender: FakeAirPlay,
    den: audiosync_airplay::discovery::Device,
    /// Out of reach from the next launch on.
    den_far: bool,
    /// Another network speaker, there from the launch on.
    loft: Option<audiosync_airplay::discovery::Device>,
    cast: FakeCast,
    held: bool,
    gone: Vec<Candidate>,
    unread: bool,
    /// What the desk reads in its other port.
    port: f32,
    /// The desk is a USB output, which the app follows only while it is on.
    usb: bool,
    /// What each port of the desk last read.
    ports: [(&'static str, f32); 3],
    /// When the last act ended.
    clock: Instant,
}

thread_local! {
    /// The poll since the last act, and whether the network speaker was on.
    static LOOKS: std::cell::Cell<(u32, u32, bool)> = const { std::cell::Cell::new((0, 0, false)) };
    static TRACED: std::cell::RefCell<Option<(std::path::PathBuf, usize)>> =
        const { std::cell::RefCell::new(None) };
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static APP_STAYS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SEEN: std::cell::RefCell<(u64, String)> = std::cell::RefCell::default();
    static SHOWN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static FAKE: std::cell::RefCell<Option<Shared<Fake>>> = const { std::cell::RefCell::new(None) };
    /// Who moved the default since the last step, and why.
    static CHOSEN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The clock scene played, and how long its fades take.
    static FADE_TIME: std::cell::RefCell<Option<(String, u64)>> =
        const { std::cell::RefCell::new(None) };
    /// How long the system takes to set an output, in real ms.
    static SETTING_TAKES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The outputs set for all, those set for one app, the records saved and the lists read.
    static WRITTEN: std::cell::Cell<[u32; 4]> = const { std::cell::Cell::new([0; 4]) };
    /// The clock scene's own time, and each default the app reads, output it gives back and refusal, at that time.
    static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static DEFAULTS_READ: std::cell::RefCell<Vec<(u64, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static GIVEN_BACK: std::cell::RefCell<Vec<(u64, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static COUNTED: std::cell::RefCell<Option<Counted>> = const { std::cell::RefCell::new(None) };
    /// The role the system refuses to move from the next act on, and the one it refuses now.
    /// The act the clock is past, for the writes that follow it.
    static STEP: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Whether the next clock keeps the app's own log.
    static LOGGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the next clock's app never saw the desk, so its id is new when it comes.
    static NO_DESK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the app sent while a quit took it down, before the next one starts.
    static SENT_AT_QUIT: std::cell::RefCell<Vec<(String, f64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// What the app sent before a kill took it down.
    static SENT_AT_KILL: std::cell::RefCell<Vec<(String, f64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Where the system moved the default as an output was plugged in.
    static PLUGGED_IN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// Which of its plays a row is in, and the app's own log of it.
    static PLAY: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static PLAY_LOG: std::cell::RefCell<Option<(DebugLog, std::path::PathBuf)>> =
        const { std::cell::RefCell::new(None) };
    /// Where the call's app is put, by the app and then by him, and what its record on disk holds.
    static CALL_PLAN: std::cell::Cell<Option<CallPlan>> = const { std::cell::Cell::new(None) };
    static CALL_TOLD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static APP_DISK: std::cell::RefCell<Option<AppDisk>> = const { std::cell::RefCell::new(None) };
    /// How long the speakers are gone as Linux moves the default, in ms.
    static GONE_FOR: std::cell::Cell<u64> = const { std::cell::Cell::new(100) };
    static WILL_REFUSE: std::cell::Cell<Option<Role>> = const { std::cell::Cell::new(None) };
    static REFUSED: std::cell::Cell<Option<Role>> = const { std::cell::Cell::new(None) };
    /// Every write of the default and of an app's output, and what each role read last, by the scene's own time.
    static WRITES: std::cell::RefCell<[Vec<String>; 2]> =
        const { std::cell::RefCell::new([Vec::new(), Vec::new()]) };
    static LAST_READ: std::cell::RefCell<[String; 2]> =
        const { std::cell::RefCell::new([String::new(), String::new()]) };
    /// The writes the system refused.
    static TRIES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// What each play of one scene played, kept in place of its later prints.
    static PLAYED: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// In real ms, for one change of a scene or, by the job, for all of them.
/// While one lives, an ended stream ages by the scene's clock alone, also when the machine stands still.
struct Still;

thread_local! {
    static STILL: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

impl Still {
    fn now() -> Still {
        STILL.set(Some(std::time::Instant::now()));
        Still
    }
}

impl Drop for Still {
    fn drop(&mut self) {
        STILL.set(None);
    }
}

/// The time the app's look at its ended streams goes by, put into both versions by `orders_fault.sh`.
pub(super) fn at_the_act(now: std::time::Instant) -> std::time::Instant {
    STILL.get().unwrap_or(now)
}

fn setting_takes() -> u64 {
    let all = std::env::var("AUDIOSYNC_SETTING_TAKES").ok();
    let all: u64 = all.and_then(|ms| ms.parse().ok()).unwrap_or(0);
    // HEAD ONLY
    let ours = std::env::var("AUDIOSYNC_OURS_TAKES").ok();
    let all = all.max(ours.and_then(|ms| ms.parse().ok()).unwrap_or(0));
    // HEAD ONLY ENDS
    SETTING_TAKES.get().max(all)
}

fn setting_takes_its_time() {
    std::thread::sleep(Duration::from_millis(setting_takes()));
}

/// One change of the source, counted up to the start of the next stream's capture.
struct Counted {
    captures: Arc<SyncRefCell<Vec<String>>>,
    volumes: crate::audio::mock::VolumeRecord,
    before: (usize, usize),
    began: Instant,
    /// At the first call the app makes after that start: the work until then and the ms for real.
    started: Option<([u32; 6], u128)>,
}

impl Counted {
    fn work(&self) -> [u32; 6] {
        let [outputs, apps, saves, lists] = WRITTEN.get();
        let read = self.volumes.reads().len() - self.before.0;
        let set = self.volumes.writes().len() - self.before.1;
        [outputs, apps, saves, lists, read as u32, set as u32]
    }

    fn look(&mut self) {
        let mut captures = self.captures.borrow().clone().into_iter();
        if self.started.is_none() && captures.any(|one| one.starts_with("capture ")) {
            self.started = Some((self.work(), self.began.elapsed().as_millis()));
        }
    }
}

/// `done`: whether the system took it. Nothing here asks the fakes or the app.
fn writes_default(role: Role, to: &str, done: bool) {
    let at = NOW.get();
    let on = LAST_READ.with_borrow(|read| short(&read[role as usize]));
    let done = if done { "done" } else { "refused" };
    WRITES.with_borrow_mut(|[default, _]| {
        let step = STEP.with_borrow(Clone::clone);
        default.push(format!("{role:?} {to} at {at} ms on {on} in {step} {done}"));
    });
}

fn gives_back(what: String) {
    GIVEN_BACK.with_borrow_mut(|given| given.push((NOW.get(), what)));
}

/// What was noted since `off`, a pick's age before it included, in ms after `off`.
fn told_after(noted: &[(u64, String)], off: u64) -> String {
    let told = noted
        .iter()
        .map(|(at, what)| (*at as i64 - off as i64, what));
    let told = told.filter(|one| one.0 >= -11_000);
    let told: Vec<String> = told
        .map(|(ms, what)| format!("{what} at {ms} ms"))
        .collect();
    told.join(", ")
}

fn worked(work: [u32; 6]) -> String {
    let [outputs, apps, saves, lists, reads, sets] = work;
    format!(
        "{outputs} outputs set, {apps} for the app, {saves} saves, {lists} lists of the outputs read, \
         {reads} levels read, {sets} levels set"
    )
}

fn written(at: usize) {
    COUNTED.with_borrow_mut(|counted| {
        if let Some(counted) = counted {
            counted.look();
        }
    });
    let mut written = WRITTEN.get();
    written[at] += 1;
    WRITTEN.set(written);
}

/// A store of a restore record, its saves counted.
struct Saves<T>(T);

impl<T: RecordStore> RecordStore for Saves<T> {
    fn load(&mut self) -> Result<Option<Record>, String> {
        self.0.load()
    }

    fn save(&mut self, record: Option<&Record>) -> Result<(), String> {
        written(2);
        self.0.save(record)
    }
}

impl<T: AppRecordStore> AppRecordStore for Saves<T> {
    fn load(&mut self) -> Result<Option<AppRecord>, String> {
        self.0.load()
    }

    fn save(&mut self, record: Option<&AppRecord>) -> Result<(), String> {
        written(2);
        self.0.save(record)
    }
}

/// Whether the scene was played before, so its lines are in the log.
fn played_before() -> bool {
    PLAYED.with_borrow(|played| played.as_ref().is_some_and(|played| !played.is_empty()))
}

/// How many times the app's own log lists the speakers as gone.
fn seen_gone() -> usize {
    PLAY_LOG.with_borrow(|kept| {
        let (log, dir) = kept.as_ref().expect("the app's log is kept");
        assert!(log.flush(Duration::from_secs(10)), "the log is written");
        let lines = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default();
        let gone = format!("({SPEAKERS}): gone");
        lines.lines().filter(|line| line.contains(&gone)).count()
    })
}

/// How many streams the app's own log says it let go, where the log is kept.
fn let_go() -> Option<usize> {
    PLAY_LOG.with_borrow(|kept| {
        let (log, dir) = kept.as_ref()?;
        assert!(log.flush(Duration::from_secs(10)), "the log is written");
        let lines = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default();
        Some(lines.matches("session ended: the capture and").count())
    })
}

/// Each fade the app holds as he acts, by the clock scene's own fade time.
fn fades_at_an_act(app: &mut App, act: &str) {
    let Some((name, fade)) = FADE_TIME.with_borrow(Clone::clone) else {
        return;
    };
    let version = env!("CARGO_PKG_VERSION");
    for entry in &app.audio_mut().retiring {
        let waited = entry.since.elapsed().as_millis() as u64;
        let faded = !entry.outputs.is_empty()
            && entry
                .outputs
                .iter()
                .all(|one| one.handle.is_faded() || one.handle.has_ended());
        let ended = faded || waited >= 500;
        // `Clock::pass` adds 500 ms to a fade that has ended.
        let age = if fade < 500 && waited >= 500 {
            waited - 500
        } else {
            waited
        };
        let held = if age >= fade && !ended { ", HELD" } else { "" };
        println!(
            "FADING {version} {name} | {act}: {age} ms old, its fade {fade} ms, ended {ended}{held}"
        );
    }
}

/// Says when a level, a gain, the default output or a fade changes, `ms`
/// after the last look; `None` right after a launch.
fn watch(app: &mut App, ms: Option<u64>) {
    if QUIET.get() {
        return;
    }
    let levels = [SPEAKERS, HEADSET, DESK, DESK_MOVED].map(|id| level(app, id));
    let console = FAKE.with_borrow(|fake| {
        let fake = fake.as_ref().map(|fake| fake.0.borrow().console.clone());
        fake.flatten()
    });
    let audio = app.audio_mut();
    let playing: Vec<(String, f32)> = audio
        .playing_ids()
        .into_iter()
        .map(|id| {
            let gain = audio.playing_params(&id).map_or(-1.0, |params| params.gain);
            (id, gain)
        })
        .collect();
    let fades = audio.retiring.len();
    let now = format!("default {console:?}, levels {levels:?}, playing {playing:?}, fades {fades}");
    SEEN.with_borrow_mut(|(at, seen)| {
        *at = ms.map_or(0, |ms| *at + ms);
        if ms.is_none() || *seen != now {
            println!(
                "WATCH {} {at} ms after the launch: {now}",
                env!("CARGO_PKG_VERSION")
            );
            *seen = now;
        }
    });
}

/// Every speaker switched on.
fn on(app: &mut App) -> Vec<String> {
    let audio = app.audio_mut();
    let local = audio.policy.enabled_ids().into_iter().map(str::to_owned);
    let mut on: Vec<String> = local.collect();
    on.extend(audio.enabled_airplay());
    on.extend(audio.cast_enabled().map(|id| id.to_string()));
    on
}

/// The log lines since the last look, then what is on, what plays and what is
/// heard.
fn trace(app: &mut App, when: &str) {
    let version = env!("CARGO_PKG_VERSION");
    let traced = TRACED.with_borrow_mut(|traced| {
        let Some((path, seen)) = traced.as_mut() else {
            return false;
        };
        // The log is written on a thread of its own.
        std::thread::sleep(Duration::from_millis(3));
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.len() < *seen {
            *seen = 0;
        }
        for line in text[*seen..].lines() {
            println!("LOG {version} {line}");
        }
        *seen = text.len();
        true
    });
    if !traced {
        return;
    }
    let levels = [SPEAKERS, HEADSET, DESK, DESK_MOVED].map(|id| (id, level(app, id)));
    let level_of = |id: &str| levels.iter().find(|one| one.0 == id).map(|one| one.1);
    let console = FAKE.with_borrow(|fake| {
        let fake = fake.as_ref().map(|fake| fake.0.borrow().console.clone());
        fake.flatten()
    });
    let network_rows: Vec<String> = app
        .snapshot()
        .speakers
        .iter()
        .filter(|speaker| matches!(SpeakerKey::parse(&speaker.id), Some(SpeakerKey::AirPlay(_))))
        .map(|speaker| format!("enabled {}, waiting {:?}", speaker.enabled, speaker.waiting))
        .collect();
    let state = app.snapshot();
    let window = format!(
        "says {} speakers, no speaker on {}, looks for AirPlay {}, found none {}, notices {:?}",
        state.active_speakers(),
        state.no_speaker_on,
        state.airplay_searching,
        state.airplay_none_found,
        state.notices
    );
    let audio = app.audio_mut();
    let sender = audio.airplay.as_ref().and_then(|airplay| airplay.status());
    let (look, ms, was_on) = LOOKS.get();
    let (look, ms) = match when {
        "poll 500 ms" => (look + 1, ms + 500),
        "poll 20 ms" => (look + 1, ms + 20),
        _ => (0, 0),
    };
    let is_on = !audio.enabled_airplay().is_empty();
    LOOKS.set((look, ms, is_on));
    if was_on != is_on {
        println!("DEN {version} counts as on: {is_on}, at look {look}, {ms} ms after the act");
    }
    let on = (
        audio.policy.enabled_ids(),
        audio.enabled_airplay(),
        audio.cast_enabled(),
    );
    let on = format!("{on:?}");
    let playing = audio.playing_ids();
    let network = audio.airplay.as_ref().map(|airplay| airplay.playing());
    let mut heard: Vec<String> = playing
        .iter()
        .map(|id| {
            let gain = audio.playing_params(id).map_or(-1.0, |params| params.gain);
            format!("{id} at {:?} x {gain}", level_of(id))
        })
        .collect();
    if let Some(id) = console.as_ref().filter(|id| *id != CABLE) {
        heard.push(format!(
            "the computer's own sound on {id} at {:?}",
            level_of(id)
        ));
    }
    if heard.is_empty() && network.as_ref().is_none_or(Vec::is_empty) {
        heard.push("NOTHING".to_owned());
    }
    let switch = &audio.default_switch;
    let switch = format!(
        "switched {}, engaged {}, holds out {}, record {}",
        switch.switched(),
        switch.engaged(),
        switch.holds_out_default(),
        switch.record().is_some()
    );
    let session = audio.running_source().is_some();
    let fades = audio.retiring.len();
    let own = String::from("none");
    // HEAD ONLY
    let own = own.replace("none", "")
        + &format!(
            "{}, has_speaker {}, can_be_heard {}",
            audio.own_output_plays,
            audio.has_speaker(),
            audio.can_be_heard()
        );
    // HEAD ONLY ENDS
    println!(
        "TRACE {version} look {look}, {ms} ms: heard {heard:?}, on {on}, playing {playing:?} {network:?}, \
         running {session}, fades {fades}, own_output_plays {own}, switch {switch}, default \
         {console:?}, network rows {network_rows:?}, window {window}, sender {sender:?}"
    );
}

/// The system tells the app of a default moved since the last look.
fn show_default(app: &mut App) {
    let console = FAKE.with_borrow(|fake| {
        let fake = fake.as_ref().map(|fake| fake.0.borrow().console.clone());
        fake.flatten()
    });
    let Some(console) = console else {
        return;
    };
    if SHOWN.replace(Some(console.clone())).as_ref() != Some(&console) {
        app.audio_mut().set_default_output(&console);
    }
}

/// Looks every 20 ms.
fn fine(app: &mut App, count: u32) {
    for at in 0..count {
        app.audio_mut().hold_ui_loop(Duration::from_millis(20));
        for entry in &mut app.audio_mut().retiring {
            entry.since -= Duration::from_millis(20);
        }
        if at % 25 == 0 {
            app.audio_mut().default_checked = None;
        }
        app.poll();
        show_default(app);
        trace(app, "poll 20 ms");
        watch(app, Some(20));
    }
}

fn aged(app: &mut App, count: u32) {
    for _ in 0..count {
        for entry in &mut app.audio_mut().retiring {
            entry.since -= Duration::from_millis(500);
        }
        polls(app, 1);
        watch(app, Some(500));
    }
}

/// The system's defaults; on Linux one default for both roles, and with none
/// configured the first sink here, the silent one last (S477).
struct System {
    fake: Shared<Fake>,
    linux: bool,
    configured: Arc<AtomicBool>,
}

impl System {
    /// Linux has one default for both roles.
    fn refuses(&self, role: Role) -> bool {
        let refused = REFUSED.get();
        refused == Some(role) || self.linux && refused.is_some()
    }
}

fn all_on(fake: &Shared<Fake>, id: &str) {
    let mut fake = fake.0.borrow_mut();
    fake.console = Some(id.to_owned());
    fake.multimedia = Some(id.to_owned());
}

/// The system's own choice: never the silent output while a real one is there.
fn system_chooses(fake: &Fake, chosen: &str, why: &str) {
    let real = fake.endpoints.iter().any(|one| one.id != CABLE);
    assert!(
        chosen != CABLE || !real,
        "the silent output, with a real one here"
    );
    let reason = if real {
        "the first real one here in the rig's order, not a real machine's"
    } else {
        "no real one is here"
    };
    let name = chosen.rsplit('.').next().unwrap_or(chosen);
    CHOSEN.with_borrow_mut(|chosen| {
        chosen.push(format!("{why}, the system chooses {name}: {reason}"));
    });
}

fn first_here(fake: &Shared<Fake>) -> &'static str {
    let fake = fake.0.borrow();
    let here = |id: &&str| fake.endpoints.iter().any(|one| one.id == *id);
    let real = [SPEAKERS, HEADSET, DESK, DESK_MOVED];
    real.into_iter().find(here).unwrap_or(CABLE)
}

impl DefaultEndpoints for System {
    fn default_id(&mut self, role: Role) -> Result<Option<String>, String> {
        let read = self.fake.default_id(role);
        if let Ok(Some(id)) = &read {
            LAST_READ.with_borrow_mut(|last| last[role as usize].clone_from(id));
        }
        if role == Role::Console
            && let Ok(Some(id)) = &read
        {
            DEFAULTS_READ.with_borrow_mut(|seen| {
                if seen.last().is_none_or(|last| last.1 != *id) {
                    seen.push((NOW.get(), id.clone()));
                }
            });
        }
        read
    }

    fn set_default(&mut self, id: &str, role: Role) -> Result<(), String> {
        setting_takes_its_time();
        written(0);
        if self.refuses(role) {
            TRIES.set(TRIES.get() + 1);
            writes_default(role, &short(id), false);
            return Err("refused".to_owned());
        }
        let set = self.fake.set_default(id, role);
        let name = id.rsplit('.').next().unwrap_or(id);
        writes_default(role, name, set.is_ok());
        CHOSEN.with_borrow_mut(|chosen| chosen.push(format!("the app sets {name} for {role:?}")));
        if id != CABLE && set.is_ok() {
            gives_back(format!("{name} for {role:?}"));
        }
        if self.linux && set.is_ok() {
            all_on(&self.fake, id);
            self.configured.store(true, Ordering::Relaxed);
        }
        set
    }

    // HEAD ONLY
    fn is_configured(&mut self) -> Option<bool> {
        let configured = self.configured.load(Ordering::Relaxed);
        self.linux.then_some(configured)
    }

    fn clear_default(&mut self) -> Result<(), String> {
        if self.refuses(Role::Console) {
            writes_default(Role::Console, "none", false);
            return Err("refused".to_owned());
        }
        let first = first_here(&self.fake);
        system_chooses(&self.fake.0.borrow(), first, "the app clears it");
        println!("CLEARED {} to {first}", env!("CARGO_PKG_VERSION"));
        gives_back(format!("cleared, so {}", short(first)));
        writes_default(Role::Console, "none", true);
        crate::audio::mock::note_sent("default cleared", 0.0);
        all_on(&self.fake, first);
        self.configured.store(false, Ordering::Relaxed);
        Ok(())
    }
    // HEAD ONLY ENDS

    fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
        written(3);
        self.fake.endpoints()
    }
}

impl Scene {
    fn launch(&mut self) {
        let mut audio = MockBackend::empty();
        for (id, level) in self.levels {
            if self.here.contains(&id) {
                let usb = self.usb && id == DESK;
                let kind = if usb {
                    OutputKind::Usb
                } else {
                    OutputKind::BuiltIn
                };
                audio.connect_output_as(id, id, kind);
                audio.set_output_level(id, level);
            }
        }
        if self.here.contains(&DESK_MOVED) {
            audio.connect_output_as(DESK_MOVED, DESK, OutputKind::BuiltIn);
            audio.set_output_level(DESK_MOVED, self.port);
        }
        audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        let console = self.fake.0.borrow().console.clone();
        SENT.take();
        let shown = console.clone();
        if let Some(console) = console {
            audio.set_default_output(&console);
        }
        if self.linux {
            audio.hold_out_default_sink();
        }
        let records = Saves(DefaultRecordFile(Some(self.path.clone())));
        let system = System {
            fake: self.fake.clone(),
            linux: self.linux,
            configured: Arc::clone(&self.configured),
        };
        audio.set_default_switch(Box::new(system), Box::new(records));
        self.sender = FakeAirPlay::new();
        if !self.den_far {
            self.sender.appear(&self.den);
        }
        if let Some(loft) = &self.loft {
            self.sender.appear(loft);
        }
        audio.set_airplay(self.sender.link(), None);
        self.cast = FakeCast::default();
        let port = audiosync_cast::discovery::DEVICE_PORT;
        self.cast.announce(KITCHEN, "Kitchen", port);
        audio.set_cast(self.cast.link());
        let file = SettingsFile::at(self.path.clone());
        let log = TRACED.with_borrow(|traced| traced.as_ref().map(|traced| traced.0.clone()));
        let log = DebugLog::new(log);
        let app = AudioAdapter::with_settings(audio, || "09.41".to_owned(), log, file);
        self.app = Some(app);
        FAKE.set(Some(self.fake.clone()));
        SHOWN.set(shown);
        watch(self.app(), None);
    }

    fn device(&self, id: &str) -> audiosync_airplay::discovery::Device {
        if id == "den" {
            self.den.clone()
        } else {
            self.loft.clone().expect("it is there")
        }
    }

    fn app(&mut self) -> &mut App {
        self.app.as_mut().unwrap()
    }

    fn free(&mut self) {
        if self.held {
            self.held = false;
            std::fs::remove_dir(&self.path).expect("the folder is removed");
            std::fs::rename(self.path.with_extension("held"), &self.path).expect("moved back");
            aged(self.app(), 2 * KEEP_ASIDE_RETRY_POLLS);
        }
    }

    fn relaunch(&mut self, held: bool) {
        self.port = level(self.app(), DESK_MOVED);
        for (id, level) in &mut self.levels {
            if self.here.contains(id) {
                let read = self.app.as_mut().unwrap().audio_mut();
                let read = read.driver_mut().endpoint_volume(id);
                *level = read.map_or(*level, |read| read.level);
            }
        }
        self.app = None;
        self.held = held && self.path.exists();
        if self.held {
            std::fs::rename(&self.path, self.path.with_extension("held")).expect("moved away");
            std::fs::create_dir(&self.path).expect("a folder stands in its place");
        }
        self.launch();
        aged(self.app(), 1);
    }

    fn port_in(&self) -> &'static str {
        let ports = [DESK, DESK_MOVED, DESK_THIRD].into_iter();
        ports.rev().find(|id| self.here.contains(id)).unwrap()
    }

    /// A slow machine ages no fade: only the acts let time pass.
    fn hold_clock(&mut self) {
        let passed = self.clock.elapsed();
        self.clock = Instant::now();
        if let Some(app) = &mut self.app {
            for entry in &mut app.audio_mut().retiring {
                entry.since = (entry.since + passed).min(self.clock);
            }
        }
    }

    fn act(&mut self, act: Act) {
        self.hold_clock();
        self.take(act);
        self.hold_clock();
    }

    fn take(&mut self, act: Act) {
        if let Some(app) = &mut self.app {
            fades_at_an_act(app, &format!("{act:?}"));
        }
        let den = SpeakerKey::AirPlay(id_of(&self.den)).to_string();
        let key = |id: &str| match id {
            "den" => den.clone(),
            "loft" => SpeakerKey::AirPlay(id_of(&loft(false))).to_string(),
            "kitchen" => SpeakerKey::Cast(KITCHEN.to_owned()).to_string(),
            id => SpeakerKey::Local(id.to_owned()).to_string(),
        };
        let zone = |app: &App| app.snapshot().zones[0].id.clone();
        match act {
            Act::On(id) => self.app().set_speaker_enabled(&key(id), true),
            Act::Off(id) => self.app().set_speaker_enabled(&key(id), false),
            Act::Start => self.app().set_running(true),
            Act::Stop => self.app().set_running(false),
            Act::Kill(_) | Act::KillUnsaved(_) | Act::KillFading(_) => {
                self.free();
                let held = match act {
                    Act::Kill(held) => {
                        aged(self.app(), 1);
                        held
                    }
                    Act::KillUnsaved(held) => held,
                    Act::KillFading(held) => {
                        self.app().poll();
                        held
                    }
                    _ => unreachable!(),
                };
                let file = std::fs::read(&self.path).ok();
                let saved = SettingsFile::at(self.path.clone()).load().0;
                println!(
                    "FILE {} {:?}",
                    env!("CARGO_PKG_VERSION"),
                    saved.local_volumes
                );
                let (console, multimedia) = {
                    let fake = self.fake.0.borrow();
                    (fake.console.clone(), fake.multimedia.clone())
                };
                // What the app does as it is dropped is undone.
                let levels = self.levels.map(|(id, _)| level(self.app(), id));
                self.port = level(self.app(), DESK_MOVED);
                let kept: Vec<&str> = self.here.clone();
                SENT_AT_KILL.set(SENT.with_borrow(Clone::clone));
                self.app = None;
                for (at, level) in levels.into_iter().enumerate() {
                    if kept.contains(&self.levels[at].0) {
                        self.levels[at].1 = level;
                    }
                }
                if let Some(file) = file {
                    std::fs::write(&self.path, file).expect("as the kill left it");
                } else {
                    let _ = std::fs::remove_file(&self.path);
                }
                {
                    let mut fake = self.fake.0.borrow_mut();
                    fake.console = console;
                    fake.multimedia = multimedia;
                }
                self.held = held && self.path.exists();
                if self.held {
                    let aside = self.path.with_extension("held");
                    std::fs::rename(&self.path, aside).expect("moved away");
                    std::fs::create_dir(&self.path).expect("a folder stands in its place");
                }
                self.launch();
                aged(self.app(), 1);
            }
            Act::Quit(held) => {
                self.free();
                self.app().save_settings();
                self.app().shut_down();
                SENT_AT_QUIT.set(SENT.with_borrow(Clone::clone));
                self.relaunch(held);
            }
            Act::ReadFile => self.free(),
            Act::Row(id, to) => Backend::set_speaker_volume(self.app(), &key(id), to),
            Act::NewZone(id) => self.app().new_zone_with(&key(id), "Upstairs"),
            Act::JoinZone(id) => {
                let zone = zone(self.app());
                self.app().move_to_zone(&key(id), &zone);
            }
            Act::ZoneVolume(to) => {
                let zone = zone(self.app());
                self.app().set_zone_volume(&zone, to);
            }
            Act::Master(to) => Backend::set_master_volume(self.app(), to),
            Act::Default(id) => {
                self.configured.store(true, Ordering::Relaxed);
                {
                    let mut fake = self.fake.0.borrow_mut();
                    fake.console = Some(id.to_owned());
                    fake.multimedia = Some(id.to_owned());
                }
                self.app().audio_mut().set_default_output(id);
                aged(self.app(), 1);
            }
            Act::Slider(id, to) => {
                let taken = self.app().audio_mut().set_device_volume(id, to);
                println!("SLIDER {} {id} to {to}: {taken}", env!("CARGO_PKG_VERSION"));
            }
            Act::KeyDown => {
                let console = self.fake.0.borrow().console.clone().unwrap_or_default();
                let read = level(self.app(), &console);
                let to = (read - 0.0625).max(0.0);
                println!("KEY {} {console} {read} to {to}", env!("CARGO_PKG_VERSION"));
                self.app().audio_mut().set_output_level(&console, to);
                self.app().poll();
            }
            Act::PlugUnread(id) => {
                self.unread = true;
                self.act(Act::Plug(id));
            }
            Act::Port(reads) => {
                let (from, to) = if self.here.contains(&DESK) {
                    (DESK, DESK_MOVED)
                } else {
                    (DESK_MOVED, DESK)
                };
                self.act(Act::Unplug(from));
                let mut moved = self.gone.pop().expect("unplugged");
                moved.id = to.to_owned();
                self.fake.0.borrow_mut().endpoints.push(moved);
                self.here.push(to);
                if to == DESK {
                    self.levels[2].1 = reads;
                }
                let audio = self.app().audio_mut();
                audio.connect_output_as(to, DESK, OutputKind::BuiltIn);
                audio.set_output_level(to, reads);
                aged(self.app(), 1);
            }
            Act::PlugAt(id, back) => {
                for (one, level) in &mut self.levels {
                    if *one == id {
                        *level = back;
                    }
                }
                self.act(Act::Plug(id));
            }
            Act::Plug(id) => {
                let at = self.gone.iter().position(|one| one.id == id);
                let back = self.gone.remove(at.expect("unplugged"));
                let by_itself = self.linux && !self.configured.load(Ordering::Relaxed);
                let stood = self.fake.0.borrow().console.clone();
                let stranded = {
                    let mut fake = self.fake.0.borrow_mut();
                    fake.endpoints.push(back);
                    let none = !self.levels.iter().any(|(one, _)| self.here.contains(one));
                    let stranded = none && fake.console.as_deref() == Some(CABLE);
                    if stranded {
                        fake.console = Some(id.to_owned());
                        fake.multimedia = Some(id.to_owned());
                    }
                    stranded
                };
                if by_itself {
                    all_on(&self.fake, first_here(&self.fake));
                }
                let console = self.fake.0.borrow().console.clone();
                PLUGGED_IN.set(console.filter(|now| stood.as_ref() != Some(now)));
                self.here.push(id);
                let left = self.levels.iter().find(|(one, _)| *one == id).unwrap().1;
                let unread = std::mem::take(&mut self.unread);
                let audio = self.app().audio_mut();
                audio.connect_output_as(id, id, OutputKind::BuiltIn);
                if unread {
                    audio.hide_output_volume(id);
                } else {
                    audio.set_output_level(id, left);
                }
                if stranded || by_itself {
                    show_default(self.app());
                }
                self.app().poll();
            }
            Act::Drawn(..) => {}
            Act::Told(id, to) => {
                self.take(Act::Level(id, to));
                // 0.9.4 has no such call and hears of it at its next poll. HEAD ONLY
                Backend::follow_volumes(self.app());
                // HEAD ONLY ENDS
            }
            Act::Unplug(id) | Act::UnplugNow(id) | Act::UnplugQuietly(id) => {
                let left = level(self.app(), id);
                for (one, level) in &mut self.levels {
                    if *one == id && left >= 0.0 {
                        *level = left;
                    }
                }
                self.app().audio_mut().disconnect_output(id);
                self.here.retain(|one| *one != id);
                {
                    let mut fake = self.fake.0.borrow_mut();
                    let gone = fake.endpoints.iter().filter(|one| one.id == id);
                    self.gone.extend(gone.cloned());
                    fake.endpoints.retain(|one| one.id != id);
                    let real = |one: &&Candidate| one.id != CABLE;
                    let next = fake.endpoints.iter().find(real).or(fake.endpoints.first());
                    let next = next.map(|one| one.id.clone());
                    if fake.console.as_deref() == Some(id) {
                        if let Some(next) = &next {
                            system_chooses(&fake, next, "the default is unplugged");
                        }
                        fake.console.clone_from(&next);
                    }
                    if fake.multimedia.as_deref() == Some(id) {
                        fake.multimedia = next;
                    }
                }
                if matches!(act, Act::Unplug(_)) {
                    aged(self.app(), 1);
                } else {
                    show_default(self.app());
                    if matches!(act, Act::UnplugNow(_)) {
                        self.app().poll();
                    }
                }
            }
            Act::Auto(id) => self.app().set_auto_connect(&key(id), true),
            Act::PortTo(to) => {
                let from = self.port_in();
                let left = level(self.app(), from);
                self.act(Act::Unplug(from));
                for (id, level) in &mut self.ports {
                    if *id == from {
                        *level = left;
                    }
                }
                let mut moved = self.gone.pop().expect("unplugged");
                moved.id = to.to_owned();
                self.fake.0.borrow_mut().endpoints.push(moved);
                self.here.push(to);
                let reads = self.ports.iter().find(|port| port.0 == to).unwrap().1;
                let audio = self.app().audio_mut();
                audio.connect_output_as(to, DESK, OutputKind::BuiltIn);
                audio.set_output_level(to, reads);
                aged(self.app(), 1);
            }
            Act::Another => {
                let mut fake = self.fake.0.borrow_mut();
                let desk = fake.endpoints.iter().find(|one| one.id == DESK);
                let mut other = desk.expect("the desk is there").clone();
                other.id = DESK_MOVED.to_owned();
                fake.endpoints.push(other);
                drop(fake);
                self.here.push(DESK_MOVED);
                let audio = self.app().audio_mut();
                audio.connect_output_as(DESK_MOVED, DESK, OutputKind::BuiltIn);
                audio.set_output_level(DESK_MOVED, 0.7);
                aged(self.app(), 1);
            }
            Act::PlugMoved => {
                {
                    let mut fake = self.fake.0.borrow_mut();
                    let mut moved = self.gone.pop().expect("unplugged");
                    moved.id = DESK_MOVED.to_owned();
                    fake.endpoints.insert(0, moved);
                    fake.console = Some(DESK_MOVED.to_owned());
                    fake.multimedia = Some(DESK_MOVED.to_owned());
                }
                let audio = self.app().audio_mut();
                audio.connect_output_as(DESK_MOVED, DESK, OutputKind::BuiltIn);
                audio.set_output_level(DESK_MOVED, 0.4);
                audio.set_default_output(DESK_MOVED);
                aged(self.app(), 1);
                let level = level(self.app(), DESK_MOVED);
                println!("LEVEL {} moved desk: {level}", env!("CARGO_PKG_VERSION"));
            }
            // The default stays where it is, as in the random orders.
            Act::PlugMovedQuietly => {
                let mut moved = self.gone.pop().expect("unplugged");
                moved.id = DESK_MOVED.to_owned();
                self.fake.0.borrow_mut().endpoints.push(moved);
                let audio = self.app().audio_mut();
                audio.connect_output_as(DESK_MOVED, DESK, OutputKind::BuiltIn);
                audio.set_output_level(DESK_MOVED, 0.4);
                self.app().poll();
                watch(self.app(), Some(0));
            }
            Act::DefaultNow(id) => {
                self.configured.store(true, Ordering::Relaxed);
                {
                    let mut fake = self.fake.0.borrow_mut();
                    fake.console = Some(id.to_owned());
                    fake.multimedia = Some(id.to_owned());
                }
                self.app().audio_mut().set_default_output(id);
                self.app().audio_mut().default_checked = None;
                self.app().poll();
                watch(self.app(), Some(0));
            }
            Act::Fine(count) => {
                watch(self.app(), Some(0));
                fine(self.app(), count);
            }
            Act::DenAway(away) => {
                if away {
                    self.sender.state(&self.den, SpeakerState::Unannounced);
                    self.sender.gone(&self.den);
                } else {
                    self.sender.appear(&self.den);
                }
                aged(self.app(), 1);
            }
            Act::PlugHeadset => {
                {
                    let mut fake = self.fake.0.borrow_mut();
                    let at = self.gone.iter().position(|one| one.id == HEADSET);
                    let back = self.gone.remove(at.expect("unplugged"));
                    fake.endpoints.push(back);
                }
                self.here.push(HEADSET);
                let audio = self.app().audio_mut();
                audio.connect_output_as(HEADSET, HEADSET, OutputKind::BuiltIn);
                audio.set_output_level(HEADSET, 0.6);
                aged(self.app(), 1);
            }
            Act::Level(id, to) => {
                for (one, level) in &mut self.levels {
                    if *one == id {
                        *level = to;
                    }
                }
                self.app().audio_mut().set_output_level(id, to);
            }
            Act::Muted(id) => self.app().audio_mut().mute_output(id, true),
            Act::Hidden(id) => self.app().audio_mut().hide_output_volume(id),
            Act::Busy(id, busy) => {
                let error = busy.then_some(BackendError::DeviceBusy);
                self.app().audio_mut().fail_output(id, error);
                if busy {
                    self.app().audio_mut().end_renderer(id);
                }
                aged(self.app(), 1);
            }
            Act::HoldFades => self.app().audio_mut().driver().hold_fades(true),
            Act::SavePreset => {
                let _ = Backend::save_preset(self.app(), "Mine");
            }
            Act::Recall => {
                let id = self.app().snapshot().presets[0].id.clone();
                Backend::recall_preset(self.app(), &id);
            }
            Act::DenFar => self.den_far = true,
            Act::Loft { asks, now } => {
                let loft = loft(asks);
                if now {
                    self.sender.appear(&loft);
                }
                self.loft = Some(loft);
            }
            Act::Shut(id) => {
                let error = BackendError::UnsupportedFormat;
                self.app().audio_mut().fail_output(id, Some(error));
            }
            Act::Connects(id) => {
                let device = self.device(id);
                self.sender.state(&device, SpeakerState::Playing);
                self.app().poll();
            }
            Act::Refuses(id) => {
                let device = self.device(id);
                self.sender.fail(&device, ErrorKind::PasswordRequired);
                self.app().poll();
            }
            Act::Polls(count) => {
                self.app().audio_mut().driver().hold_fades(false);
                aged(self.app(), count);
            }
        }
    }
}

fn loft(asks: bool) -> audiosync_airplay::discovery::Device {
    device(2, "Loft", if asks { APPLE_TV_TXT } else { OPEN_TXT })
}

fn scene_in(dir: &Path, linux: bool) -> Scene {
    let calls = Calls::default();
    let mut fake = Fake::new(&calls);
    let desk = Candidate {
        id: DESK.to_owned(),
        ..fake.endpoints[1].clone()
    };
    fake.endpoints.push(desk);
    Scene {
        app: None,
        fake: Shared(Arc::new(SyncRefCell::new(fake))),
        configured: Arc::default(),
        calls,
        path: dir.join(settings::FILE_NAME),
        linux,
        levels: [(SPEAKERS, 0.3), (HEADSET, 0.6), (DESK, 0.4)],
        here: vec![SPEAKERS, HEADSET, DESK],
        sender: FakeAirPlay::new(),
        den: device(1, "Den", OPEN_TXT),
        den_far: false,
        loft: None,
        cast: FakeCast::default(),
        held: false,
        gone: Vec::new(),
        unread: false,
        port: 0.4,
        usb: false,
        ports: [(DESK, 0.4), (DESK_MOVED, 0.7), (DESK_THIRD, 0.9)],
        clock: Instant::now(),
    }
}

fn play_scene(name: &str, linux: bool, acts: &[Act]) {
    let version = env!("CARGO_PKG_VERSION");
    let dir = test_dir(&format!("scene-{}-{linux}", name.replace([' ', ','], "-")));
    let mut scene = scene_in(&dir, linux);
    if let Some(Act::Drawn(speakers, headset, desk)) = acts.first() {
        scene.levels = [(SPEAKERS, *speakers), (HEADSET, *headset), (DESK, *desk)];
    }
    scene.launch();
    aged(scene.app(), 1);
    let mut starts = 0;
    scene.calls.borrow_mut().clear();
    for act in acts {
        scene.act(*act);
        show_default(scene.app());
        let sent: Vec<String> = SENT
            .take()
            .into_iter()
            .map(|(what, gain)| format!("{what} {gain:.3}"))
            .collect();
        println!("SENT {version} scene {name}, linux {linux}, {act:?}: {sent:?}");
        if matches!(
            act,
            Act::Kill(_) | Act::KillUnsaved(_) | Act::KillFading(_) | Act::Quit(_)
        ) {
            starts = 0;
        }
        if name.starts_with("drawn") {
            let aside = scene.path.with_extension("held");
            let path = if scene.held { &aside } else { &scene.path };
            if path.is_file() {
                let volumes = SettingsFile::at(path.clone()).load().0.local_volumes;
                println!(
                    "FILE {version} scene {name}, linux {linux}, {act:?}: held {}, {volumes:?}",
                    scene.held
                );
            }
        }
        let sets = std::mem::take(&mut *scene.calls.borrow_mut());
        let sets: Vec<String> = sets
            .into_iter()
            .filter(|call| call.starts_with("set Console"))
            .collect();
        let console = scene.fake.0.borrow().console.clone();
        let sent: Vec<String> = scene
            .sender
            .take_calls()
            .into_iter()
            .filter_map(|call| {
                let text = format!("{call:?}");
                let at = text
                    .find("volume: ")
                    .or(text.starts_with("Volume").then_some(0))
                    .or(text.starts_with("MasterGain").then_some(0))?;
                Some(text[at..].chars().take(50).collect())
            })
            .collect();
        // None picked: this version leaves the default to the system (24e3f5207),
        // 0.9.4 writes its first built-in output by ID (default_output.rs put_back).
        if name == "drawn 33441" && linux && matches!(act, Act::UnplugNow(_)) {
            let old = version == "0.9.4";
            let takes = if old { DESK } else { HEADSET };
            assert_eq!(
                console.as_deref(),
                Some(takes),
                "after the unplug in {version}"
            );
            assert_eq!(sets.is_empty(), !old, "{version} wrote {sets:?}");
        }
        let levels = scene.levels.map(|(id, _)| level(scene.app(), id));
        let port = level(scene.app(), DESK_MOVED);
        let audio = scene.app().audio_mut();
        let gains = audio.driver().start_gains().to_vec();
        let new = gains[starts.min(gains.len())..].to_vec();
        starts = gains.len();
        let playing: Vec<(String, f32)> = audio
            .playing_ids()
            .into_iter()
            .map(|id| {
                let gain = audio.playing_params(&id).map_or(-1.0, |params| params.gain);
                (id, gain)
            })
            .collect();
        let running = audio.running_source().is_some();
        let rows: Vec<f64> = audio
            .airplay_speakers()
            .iter()
            .map(|speaker| speaker.volume)
            .collect();
        let cast = {
            let state = scene.cast.state();
            state.volumes.clone()
        };
        println!(
            "LEVEL {version} scene {name}, linux {linux}, {act:?}: master {}, default {console:?}, \
             running {running}, playing {playing:?}, started {new:?}, moved {sets:?}, \
             levels {levels:?}, other port {port}, Den's row {rows:?}, sent {sent:?}, Cast {cast:?}, on {:?}",
            scene.app().snapshot().master_volume,
            on(scene.app())
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn scene_of_the_5000() {
    use Act::*;
    let scenes: &[(&str, &[Act])] = &[
        (
            "own output, unplugged and picked in the fade, quiet",
            &[
                On(DESK),
                Polls(1),
                Level(DESK, 0.05),
                Polls(1),
                Unplug(DESK),
                Off(SPEAKERS),
                Off(DESK),
                Plug(DESK),
                DefaultNow(DESK),
                Fine(100),
                Polls(20),
            ],
        ),
        (
            "own output, unplugged and picked in the fade, loud",
            &[
                On(DESK),
                Polls(1),
                Level(DESK, 0.9),
                Polls(1),
                Unplug(DESK),
                Off(SPEAKERS),
                Off(DESK),
                Plug(DESK),
                DefaultNow(DESK),
                Fine(100),
                Polls(20),
            ],
        ),
        (
            "36119",
            &[
                Level(DESK, 0.8),
                Polls(1),
                On(DESK),
                DefaultNow(DESK),
                Level(DESK, 0.36),
                KillFading(false),
                Fine(100),
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "13586",
            &[
                Level(DESK, 0.8),
                Polls(1),
                On(DESK),
                Level(DESK, 0.14),
                DefaultNow(DESK),
                KillFading(false),
                Fine(100),
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "27704",
            &[
                Level(DESK, 0.02),
                Polls(1),
                Kill(true),
                On(DESK),
                Level(DESK, 0.61),
                Polls(1),
                ReadFile,
                Default(HEADSET),
                Off(DESK),
                Polls(4),
                On(DESK),
                Polls(4),
            ],
        ),
        (
            "4366",
            &[
                Kill(true),
                On(HEADSET),
                Level(HEADSET, 0.97),
                Polls(1),
                ReadFile,
                Quit(false),
                Start,
                Polls(4),
            ],
        ),
        (
            "9193",
            &[
                On(HEADSET),
                SavePreset,
                Kill(true),
                HoldFades,
                Level(HEADSET, 0.04),
                Fine(5),
                ReadFile,
                On(SPEAKERS),
                Stop,
                Kill(false),
                Recall,
                Fine(100),
            ],
        ),
        (
            "27909",
            &[
                Start,
                Busy(DESK, false),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.2),
                Stop,
                On(DESK),
                Polls(5),
                Kill(false),
                Start,
                On("den"),
                Polls(4),
            ],
        ),
        (
            "40789",
            &[
                Default(HEADSET),
                Quit(true),
                On(SPEAKERS),
                Level(SPEAKERS, 0.2),
                Fine(5),
                ReadFile,
                DefaultNow(SPEAKERS),
                Stop,
                DefaultNow(DESK),
                Polls(14),
                On(DESK),
                Polls(4),
            ],
        ),
        (
            "41214",
            &[
                On("den"),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.1),
                Fine(1),
                Stop,
                Start,
                Polls(3),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Stop,
                Polls(14),
                On(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "37950",
            &[
                On(HEADSET),
                Level(HEADSET, 0.0),
                Fine(1),
                Off(SPEAKERS),
                Off(HEADSET),
                Level(HEADSET, 0.2),
                Fine(1),
                On(HEADSET),
                Polls(3),
            ],
        ),
        (
            "39236",
            &[
                Off(SPEAKERS),
                Default(DESK),
                Level(DESK, 0.2),
                Polls(1),
                On(DESK),
                Level(DESK, 0.9),
                Fine(1),
                Off(DESK),
                Level(DESK, 0.34),
                Fine(1),
                Kill(true),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "a row moved a look before the speaker goes away, down",
            &[
                Row("den", 20.0),
                Polls(1),
                DenAway(true),
                Kill(false),
                DenAway(false),
                On("den"),
                Polls(2),
            ],
        ),
        (
            "a row moved just before the speaker goes away, down",
            &[
                Row("den", 20.0),
                DenAway(true),
                Kill(false),
                DenAway(false),
                On("den"),
                Polls(2),
            ],
        ),
        (
            "a row moved just before the speaker goes away, up",
            &[
                Row("den", 93.0),
                DenAway(true),
                Kill(false),
                DenAway(false),
                On("den"),
                Polls(2),
            ],
        ),
        (
            "slider while off, back at the level before it",
            &[
                Level(HEADSET, 0.7),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Stop,
                Polls(20),
                Slider(HEADSET, 0.1),
                Polls(1),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                Start,
                Polls(4),
            ],
        ),
        (
            "slider while off, never played, back at the level before it",
            &[
                Level(HEADSET, 0.7),
                Polls(1),
                Slider(HEADSET, 0.1),
                Polls(1),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "played at 0.1, slider while off, back at the level before it",
            &[
                Level(HEADSET, 0.7),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.1),
                Polls(2),
                Stop,
                Polls(20),
                Slider(HEADSET, 0.1),
                Polls(1),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                Start,
                Polls(4),
            ],
        ),
        (
            "slider while switched off, back at the level before it",
            &[
                Level(HEADSET, 0.7),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Stop,
                Polls(20),
                Off(HEADSET),
                Polls(1),
                Slider(HEADSET, 0.1),
                Polls(1),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "slider on the default output while off, back at the level before it",
            &[
                Default(SPEAKERS),
                Level(SPEAKERS, 0.7),
                Polls(1),
                On(SPEAKERS),
                Polls(4),
                Stop,
                Polls(20),
                Slider(SPEAKERS, 0.1),
                Polls(1),
                Unplug(SPEAKERS),
                PlugAt(SPEAKERS, 0.7),
                Default(SPEAKERS),
                Start,
                Polls(4),
            ],
        ),
        (
            "unplugged while it plays, back at the level from before the start",
            &[
                Level(HEADSET, 0.7),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.1),
                Polls(2),
                Unplug(HEADSET),
                Polls(2),
                PlugAt(HEADSET, 0.7),
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "ports 1, B reads 0.3",
            &[
                Level(DESK, 0.3),
                Polls(1),
                On(DESK),
                Polls(2),
                Level(DESK, 0.8),
                Polls(2),
                Port(0.3),
                Polls(3),
                Port(0.8),
                Polls(3),
                Stop,
                Polls(20),
            ],
        ),
        (
            "ports 1, B reads 0.8",
            &[
                Level(DESK, 0.3),
                Polls(1),
                On(DESK),
                Polls(2),
                Level(DESK, 0.8),
                Polls(2),
                Port(0.8),
                Polls(3),
                Port(0.8),
                Polls(3),
                Stop,
                Polls(20),
            ],
        ),
        (
            "ports 2",
            &[
                Level(DESK, 0.9),
                Polls(1),
                On(DESK),
                Polls(2),
                Port(0.3),
                Polls(3),
                Port(0.3),
                Polls(3),
                Kill(false),
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "ports 3, B reads 0.3",
            &[
                Level(DESK, 0.3),
                Polls(1),
                On(DESK),
                Polls(2),
                Level(DESK, 0.7),
                Polls(2),
                Stop,
                Fine(10),
                Level(DESK, 0.1),
                Polls(20),
                Port(0.3),
                Polls(1),
                Port(0.1),
                Polls(1),
                Start,
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "ports 3, B reads 0.1",
            &[
                Level(DESK, 0.3),
                Polls(1),
                On(DESK),
                Polls(2),
                Level(DESK, 0.7),
                Polls(2),
                Stop,
                Fine(10),
                Level(DESK, 0.1),
                Polls(20),
                Port(0.1),
                Polls(1),
                Port(0.1),
                Polls(1),
                Start,
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "refused 4, back at 0.8",
            &[
                On(DESK),
                On(HEADSET),
                Polls(2),
                Busy(HEADSET, true),
                Unplug(HEADSET),
                PlugUnread(HEADSET),
                Polls(4),
                Level(HEADSET, 0.8),
                Busy(HEADSET, false),
                Polls(12),
                Level(HEADSET, 0.2),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "refused 4 on its first play, back at 0.8",
            &[
                On(DESK),
                Polls(2),
                Unplug(HEADSET),
                Busy(HEADSET, true),
                On(HEADSET),
                PlugUnread(HEADSET),
                Polls(4),
                Level(HEADSET, 0.8),
                Busy(HEADSET, false),
                Polls(12),
                Level(HEADSET, 0.2),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "refused 4, back at 0.3",
            &[
                On(DESK),
                On(HEADSET),
                Polls(2),
                Busy(HEADSET, true),
                Unplug(HEADSET),
                PlugUnread(HEADSET),
                Polls(4),
                Level(HEADSET, 0.3),
                Busy(HEADSET, false),
                Polls(12),
                Level(HEADSET, 0.5),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "refused 4 on its first play, back at 0.3",
            &[
                On(DESK),
                Polls(2),
                Unplug(HEADSET),
                Busy(HEADSET, true),
                On(HEADSET),
                PlugUnread(HEADSET),
                Polls(4),
                Level(HEADSET, 0.3),
                Busy(HEADSET, false),
                Polls(12),
                Level(HEADSET, 0.5),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "unplugged 5",
            &[
                Level(HEADSET, 0.1),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Off(HEADSET),
                Fine(12),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                Polls(20),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "unplugged 5, another plays on",
            &[
                Level(HEADSET, 0.1),
                Polls(1),
                On(DESK),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Off(HEADSET),
                Fine(12),
                Unplug(HEADSET),
                PlugAt(HEADSET, 0.7),
                Polls(20),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "killed 6",
            &[
                On(HEADSET),
                Polls(2),
                Stop,
                Polls(20),
                Level(HEADSET, 0.9),
                Polls(1),
                Start,
                Polls(2),
                Level(HEADSET, 0.7),
                Polls(2),
                Kill(false),
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "1804, a network speaker not heard yet",
            &[
                On("den"),
                Level(SPEAKERS, 0.6),
                Polls(2),
                Stop,
                Fine(19),
                KeyDown,
                Polls(20),
            ],
        ),
        (
            "1804, no speaker on",
            &[
                Start,
                Level(SPEAKERS, 0.6),
                Polls(2),
                Stop,
                Fine(19),
                KeyDown,
                Polls(20),
            ],
        ),
        (
            "1804, he picks the computer while a speaker plays there",
            &[
                On(SPEAKERS),
                Polls(2),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.6),
                Polls(2),
                Stop,
                Fine(19),
                KeyDown,
                Polls(20),
            ],
        ),
        (
            "1804, he picks the computer while the headset plays",
            &[
                On(HEADSET),
                Polls(2),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.6),
                Polls(2),
                Stop,
                Fine(19),
                KeyDown,
                Polls(20),
            ],
        ),
        (
            "exact 37950",
            &[
                Level(SPEAKERS, 0.4),
                Level(HEADSET, 0.2),
                Level(DESK, 0.88),
                Fine(1),
                On(SPEAKERS),
                On(HEADSET),
                Fine(1),
                Level(HEADSET, 0.0),
                Fine(1),
                Off(SPEAKERS),
                Fine(1),
                Off(HEADSET),
                Fine(1),
                Level(HEADSET, 0.2),
                Fine(1),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "exact 41214",
            &[
                Level(SPEAKERS, 0.9),
                Fine(1),
                On("den"),
                Fine(1),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.37),
                Fine(1),
                Stop,
                Start,
                Polls(3),
                Level(SPEAKERS, 0.9),
                Fine(1),
                Stop,
                Polls(14),
                On(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "exact 27909",
            &[
                Level(SPEAKERS, 0.47),
                Fine(1),
                On(SPEAKERS),
                Fine(1),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 0.69),
                Fine(1),
                Stop,
                On(DESK),
                Polls(5),
                Kill(false),
                Start,
                On("den"),
                Polls(4),
            ],
        ),
        (
            "exact 27704",
            &[
                Level(DESK, 0.02),
                Kill(true),
                On(DESK),
                Fine(1),
                Level(DESK, 0.61),
                Fine(1),
                ReadFile,
                DefaultNow(HEADSET),
                Off(DESK),
                On(DESK),
                Polls(4),
            ],
        ),
        (
            "exact 39236",
            &[
                Level(SPEAKERS, 0.45),
                Level(HEADSET, 0.23),
                Level(DESK, 0.69),
                Fine(1),
                Off(SPEAKERS),
                DefaultNow(DESK),
                Level(DESK, 0.2),
                Fine(1),
                On(DESK),
                Fine(1),
                Level(DESK, 0.9),
                Fine(1),
                Off(DESK),
                Level(DESK, 0.34),
                Fine(1),
                Kill(true),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "exact 13586",
            &[
                Level(SPEAKERS, 0.18),
                Level(HEADSET, 0.0),
                Level(DESK, 0.49),
                Fine(1),
                On(DESK),
                Fine(1),
                Level(DESK, 0.14),
                Fine(1),
                Auto("den"),
                DefaultNow(DESK),
                Fine(1),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "exact 9193",
            &[
                Level(SPEAKERS, 0.24),
                Level(HEADSET, 0.6),
                Level(DESK, 0.17),
                Fine(1),
                On(HEADSET),
                SavePreset,
                Kill(true),
                HoldFades,
                Level(HEADSET, 0.04),
                Fine(1),
                ReadFile,
                On(SPEAKERS),
                Stop,
                Kill(false),
                Recall,
                Polls(4),
            ],
        ),
        (
            "exact 40789",
            &[
                Level(SPEAKERS, 0.9),
                Level(HEADSET, 0.21),
                Level(DESK, 0.0),
                Fine(1),
                Default(HEADSET),
                Quit(true),
                On(SPEAKERS),
                Level(SPEAKERS, 0.64),
                ReadFile,
                Default(SPEAKERS),
                Stop,
                Default(DESK),
                Polls(14),
                On(DESK),
                Polls(4),
            ],
        ),
        (
            "drawn 14140",
            &[
                Drawn(0.93, 0.21, 0.04),
                On("kitchen"),
                UnplugNow(SPEAKERS),
                Off("kitchen"),
                Off(SPEAKERS),
                Plug(SPEAKERS),
                DefaultNow(SPEAKERS),
                Told(SPEAKERS, 0.2),
                Polls(3),
            ],
        ),
        (
            "drawn 33441",
            &[
                Drawn(0.67, 0.54, 0.14),
                Start,
                UnplugNow(SPEAKERS),
                Off(SPEAKERS),
                Plug(SPEAKERS),
                DefaultNow(SPEAKERS),
                Told(SPEAKERS, 0.2),
                Polls(3),
            ],
        ),
        (
            "drawn 18289",
            &[
                Drawn(0.51, 0.93, 0.37),
                On(DESK),
                UnplugNow(DESK),
                Off(SPEAKERS),
                Off(DESK),
                Plug(DESK),
                DefaultNow(DESK),
                Told(DESK, 0.2),
                Polls(3),
            ],
        ),
        (
            "drawn 6857",
            &[
                Drawn(0.0, 0.02, 0.0),
                On(DESK),
                UnplugNow(DESK),
                Off(SPEAKERS),
                Off(DESK),
                Plug(DESK),
                DefaultNow(DESK),
                Told(DESK, 0.2),
                Polls(3),
            ],
        ),
        (
            "drawn 16872",
            &[
                Drawn(0.52, 0.95, 0.33),
                Row("den", 83.0),
                DenAway(true),
                KillFading(false),
                DenAway(false),
                On("den"),
            ],
        ),
        (
            "drawn 39236",
            &[
                Drawn(0.45, 0.23, 0.69),
                Off(SPEAKERS),
                DefaultNow(DESK),
                Told(DESK, 0.2),
                On(DESK),
                Off(DESK),
                Told(DESK, 0.34),
                KillFading(true),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "drawn 430",
            &[
                Drawn(0.0, 0.1, 0.59),
                Busy(SPEAKERS, true),
                On(SPEAKERS),
                Off(SPEAKERS),
                Told(SPEAKERS, 0.2),
                On(SPEAKERS),
                Polls(3),
                Told(SPEAKERS, 0.9),
                Off(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "exact 14140",
            &[
                Level(SPEAKERS, 0.93),
                Level(HEADSET, 0.21),
                Level(DESK, 0.04),
                Fine(1),
                On("kitchen"),
                Fine(1),
                Level(SPEAKERS, 0.44),
                Fine(1),
                Unplug(SPEAKERS),
                Off("kitchen"),
                Off(SPEAKERS),
                Fine(1),
                Plug(SPEAKERS),
                DefaultNow(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "exact 17118",
            &[
                Level(SPEAKERS, 0.63),
                Level(HEADSET, 0.61),
                Level(DESK, 0.66),
                Fine(1),
                On("kitchen"),
                Level(HEADSET, 0.01),
                Fine(1),
                Level(SPEAKERS, 0.16),
                Fine(1),
                Auto(DESK),
                DefaultNow(SPEAKERS),
                Fine(1),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "exact 4366",
            &[
                Level(SPEAKERS, 0.0),
                Level(HEADSET, 0.41),
                Level(DESK, 0.21),
                Kill(true),
                On(HEADSET),
                Fine(1),
                Level(HEADSET, 0.97),
                Fine(1),
                ReadFile,
                Muted(HEADSET),
                Fine(1),
                Quit(false),
                Start,
                Polls(4),
            ],
        ),
        (
            "slid 1, a quit",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Quit(false),
                Polls(2),
                Slider(HEADSET, 0.5),
                Polls(1),
                Slider(HEADSET, 0.2),
                Polls(1),
                Start,
                Polls(4),
            ],
        ),
        (
            "slid 2, a kill, back to 0.2 after the late read",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Kill(true),
                Polls(2),
                ReadFile,
                Slider(HEADSET, 0.5),
                Polls(1),
                Slider(HEADSET, 0.2),
                Polls(1),
                Start,
                Polls(4),
            ],
        ),
        (
            "slid 2, a kill, back to 0.2 before the late read",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Kill(true),
                Polls(2),
                Slider(HEADSET, 0.5),
                Polls(1),
                Slider(HEADSET, 0.2),
                Polls(1),
                ReadFile,
                Start,
                Polls(4),
            ],
        ),
        (
            "slid 3, a kill, back to 0.25 after the late read",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Kill(true),
                Polls(2),
                ReadFile,
                Slider(HEADSET, 0.5),
                Polls(1),
                Slider(HEADSET, 0.25),
                Polls(1),
                Start,
                Polls(4),
            ],
        ),
        (
            "slid 3, a kill, back to 0.25 before the late read",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Kill(true),
                Polls(2),
                Slider(HEADSET, 0.5),
                Polls(1),
                Slider(HEADSET, 0.25),
                Polls(1),
                ReadFile,
                Start,
                Polls(4),
            ],
        ),
        (
            "unread 4",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                Hidden(HEADSET),
                On(HEADSET),
                Fine(5),
                Stop,
                Fine(2),
                Level(HEADSET, 0.2),
                Fine(5),
                Start,
                Polls(2),
                Level(HEADSET, 0.5),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "unread at the quit",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(2),
                Hidden(HEADSET),
                Polls(1),
                Quit(false),
                Polls(2),
                Start,
                Polls(4),
                Stop,
                Polls(20),
            ],
        ),
        (
            "unread at a start, then a quit",
            &[
                Level(HEADSET, 0.2),
                Polls(1),
                Hidden(HEADSET),
                On(HEADSET),
                Polls(2),
                Quit(false),
                Polls(2),
                Start,
                Polls(2),
                Level(HEADSET, 0.5),
                Polls(2),
                Stop,
                Polls(20),
            ],
        ),
        (
            "exact 183, turned down in the fade",
            &[
                Level(SPEAKERS, 0.72),
                Level(HEADSET, 0.64),
                Level(DESK, 0.07),
                Fine(1),
                Start,
                Fine(1),
                Off(SPEAKERS),
                Level(SPEAKERS, 0.2),
                Fine(1),
                Polls(4),
            ],
        ),
        (
            "exact 115, turned up in the fade",
            &[
                Level(SPEAKERS, 0.78),
                Level(HEADSET, 0.09),
                Level(DESK, 0.86),
                Fine(1),
                On(DESK),
                Fine(1),
                HoldFades,
                Off(SPEAKERS),
                Level(SPEAKERS, 1.0),
                Fine(1),
                Polls(4),
            ],
        ),
        (
            "exact 122, on again in the fade and picked",
            &[
                Level(SPEAKERS, 0.97),
                Level(HEADSET, 0.9),
                Level(DESK, 0.12),
                Fine(1),
                On(DESK),
                Fine(1),
                Level(DESK, 0.72),
                Fine(1),
                Off(SPEAKERS),
                Off(DESK),
                DefaultNow(DESK),
                On(DESK),
                Polls(3),
                Level(DESK, 0.9),
                Fine(1),
                Off(DESK),
                Polls(14),
            ],
        ),
        (
            "exact 289, on again after a port and picked",
            &[
                Level(SPEAKERS, 0.97),
                Fine(1),
                On(DESK),
                Polls(14),
                Unplug(SPEAKERS),
                Off(SPEAKERS),
                Off(DESK),
                Plug(SPEAKERS),
                DefaultNow(SPEAKERS),
                On(SPEAKERS),
                Polls(3),
                Level(SPEAKERS, 0.9),
                Fine(1),
                Off(SPEAKERS),
                Polls(14),
            ],
        ),
        (
            "exact 18289, back in the fade and picked",
            &[
                Level(SPEAKERS, 0.51),
                Level(HEADSET, 0.93),
                Level(DESK, 0.37),
                Fine(1),
                On(DESK),
                Fine(1),
                Level(DESK, 0.18),
                Fine(1),
                Unplug(DESK),
                Off(SPEAKERS),
                Off(DESK),
                Plug(DESK),
                DefaultNow(DESK),
                Fine(1),
                Polls(4),
            ],
        ),
        (
            "exact 372, killed after another speaker went on in the fade",
            &[
                Level(SPEAKERS, 0.02),
                Fine(1),
                Auto(SPEAKERS),
                On("kitchen"),
                Polls(1),
                Level(SPEAKERS, 0.93),
                Fine(1),
                DefaultNow(SPEAKERS),
                Stop,
                On(HEADSET),
                Polls(3),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "34811",
            &[
                Unplug(HEADSET),
                Unplug(SPEAKERS),
                Unplug(DESK),
                Plug(SPEAKERS),
                On(HEADSET),
                Plug(DESK),
                Unplug(SPEAKERS),
                Polls(20),
            ],
        ),
        (
            "a row and a quit",
            &[Row("den", 8.0), Quit(false), On("den"), Polls(2)],
        ),
        (
            "unmute after a quit 609",
            &[Master(11.0), Master(4.0), Quit(false), Master(0.0)],
        ),
        (
            "1860",
            &[
                NewZone("den"),
                ZoneVolume(15.0),
                JoinZone(SPEAKERS),
                Kill(true),
                On("den"),
                Default(HEADSET),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "2509",
            &[
                On(HEADSET),
                Kill(true),
                Start,
                Polls(1),
                On("kitchen"),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "2991",
            &[On(HEADSET), Kill(true), Start, Polls(1), ReadFile, Polls(4)],
        ),
        (
            "1825",
            &[Kill(true), Start, On("den"), Polls(5), ReadFile, Polls(4)],
        ),
        (
            "1283",
            &[
                Start,
                Kill(true),
                Start,
                On("den"),
                Unplug(DESK),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "3534",
            &[
                Unplug(SPEAKERS),
                Start,
                Off(SPEAKERS),
                On(SPEAKERS),
                On(HEADSET),
                Polls(1),
                Polls(4),
            ],
        ),
        (
            "4482",
            &[
                Unplug(SPEAKERS),
                Start,
                Stop,
                Start,
                On(HEADSET),
                Polls(1),
                Polls(4),
            ],
        ),
        (
            "1684",
            &[
                On(SPEAKERS),
                Unplug(SPEAKERS),
                Off(SPEAKERS),
                On(SPEAKERS),
                On(HEADSET),
                Polls(1),
                Polls(4),
            ],
        ),
        (
            "2951",
            &[
                Kill(true),
                Start,
                Unplug(DESK),
                Stop,
                On(DESK),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "one out two left",
            &[
                On(HEADSET),
                Off(SPEAKERS),
                Polls(2),
                Unplug(HEADSET),
                Polls(4),
            ],
        ),
        (
            "all three out",
            &[
                On(HEADSET),
                Polls(2),
                Unplug(SPEAKERS),
                Unplug(DESK),
                Unplug(HEADSET),
                Polls(4),
            ],
        ),
        (
            "267",
            &[
                On(HEADSET),
                Default(SPEAKERS),
                Polls(1),
                Level(SPEAKERS, 0.07),
                Polls(1),
                Quit(false),
            ],
        ),
        (
            "835",
            &[
                On(HEADSET),
                Default(SPEAKERS),
                Polls(1),
                Level(SPEAKERS, 0.07),
                Polls(1),
                Stop,
                Polls(4),
            ],
        ),
        (
            "835 told late",
            &[
                On(HEADSET),
                Default(SPEAKERS),
                Polls(1),
                Level(SPEAKERS, 0.07),
                Stop,
                Polls(4),
            ],
        ),
        (
            "752",
            &[
                Busy(DESK, true),
                On(DESK),
                Default(DESK),
                Level(DESK, 0.07),
                Polls(1),
                Stop,
                Polls(4),
            ],
        ),
        (
            "2551",
            &[
                On("den"),
                Default(SPEAKERS),
                Polls(4),
                Level(SPEAKERS, 0.07),
                Polls(1),
                Kill(false),
                Polls(2),
            ],
        ),
        (
            "1965 told late",
            &[
                Start,
                Default(SPEAKERS),
                Level(SPEAKERS, 0.0),
                Kill(false),
                Polls(2),
            ],
        ),
        (
            "310",
            &[
                Start,
                Default(HEADSET),
                Unplug(HEADSET),
                Level(SPEAKERS, 0.07),
                Polls(1),
                Kill(false),
                Polls(2),
            ],
        ),
        (
            "2604",
            &[
                On(DESK),
                Default(HEADSET),
                Unplug(HEADSET),
                Level(SPEAKERS, 0.07),
                Stop,
                Polls(4),
            ],
        ),
        (
            "3868",
            &[
                On(DESK),
                Default(HEADSET),
                Unplug(HEADSET),
                Level(SPEAKERS, 0.07),
                Off(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "3431",
            &[
                Busy(SPEAKERS, true),
                Start,
                Off(SPEAKERS),
                Level(SPEAKERS, 0.07),
                Polls(8),
            ],
        ),
        (
            "3023",
            &[
                On("kitchen"),
                Default(SPEAKERS),
                Stop,
                Level(SPEAKERS, 0.07),
                Polls(5),
            ],
        ),
        (
            "3023 no default picked",
            &[
                Start,
                Polls(2),
                HoldFades,
                Stop,
                Level(SPEAKERS, 0.07),
                Polls(5),
            ],
        ),
        (
            "918",
            &[
                Start,
                Level(SPEAKERS, 0.07),
                Polls(1),
                Kill(true),
                Start,
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "791",
            &[
                On(DESK),
                Polls(1),
                Kill(true),
                Level(SPEAKERS, 0.95),
                Polls(1),
                Quit(false),
                Polls(4),
            ],
        ),
        (
            "900",
            &[
                On("den"),
                Polls(1),
                Kill(true),
                Level(SPEAKERS, 0.9),
                Polls(1),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "1390 not saved",
            &[
                Start,
                Polls(2),
                Level(SPEAKERS, 0.9),
                KillUnsaved(true),
                ReadFile,
                Fine(100),
                On(SPEAKERS),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1390 saved",
            &[
                Start,
                Polls(2),
                Level(SPEAKERS, 0.9),
                Kill(true),
                ReadFile,
                Fine(100),
                On(SPEAKERS),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1390",
            &[
                Start,
                Level(SPEAKERS, 0.07),
                Kill(true),
                Kill(true),
                Polls(4),
            ],
        ),
        (
            "4088",
            &[
                HoldFades,
                On(DESK),
                Off(DESK),
                Level(DESK, 0.07),
                Polls(1),
                On(DESK),
                Polls(1),
                Stop,
                Polls(4),
            ],
        ),
        (
            "4363",
            &[
                On(HEADSET),
                Level(SPEAKERS, 0.27),
                Polls(1),
                Unplug(HEADSET),
                HoldFades,
                Stop,
                Unplug(SPEAKERS),
                Quit(true),
                Polls(1),
                ReadFile,
                Polls(2),
            ],
        ),
        (
            "2563",
            &[
                On("den"),
                SavePreset,
                Master(0.0),
                Row("den", 82.0),
                Recall,
                Polls(2),
            ],
        ),
        (
            "3418",
            &[
                Row("kitchen", 82.0),
                On("kitchen"),
                Polls(1),
                Row("kitchen", 36.0),
                Stop,
                Polls(1),
                Start,
                Polls(2),
            ],
        ),
        (
            "940",
            &[
                On(HEADSET),
                Default(HEADSET),
                Level(HEADSET, 0.0),
                Off(HEADSET),
                Default(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "1454",
            &[
                On(HEADSET),
                Level(HEADSET, 0.31),
                Default(HEADSET),
                Off(HEADSET),
                Default(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "2970",
            &[
                On("kitchen"),
                Default(SPEAKERS),
                Off("kitchen"),
                Level(SPEAKERS, 0.07),
                Polls(1),
                Off(SPEAKERS),
                Default(DESK),
                Polls(4),
            ],
        ),
        (
            "795",
            &[
                Level(SPEAKERS, 0.2),
                On(SPEAKERS),
                Polls(4),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Kill(true),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "372 fade held",
            &[
                Auto(SPEAKERS),
                On("kitchen"),
                Polls(1),
                Level(SPEAKERS, 0.93),
                Polls(1),
                DefaultNow(SPEAKERS),
                KillFading(false),
                Fine(100),
            ],
        ),
        (
            "21690 fade held",
            &[
                On("kitchen"),
                Auto(SPEAKERS),
                On(DESK),
                Polls(1),
                DefaultNow(SPEAKERS),
                Level(SPEAKERS, 1.0),
                KillFading(false),
                Fine(100),
            ],
        ),
        (
            "372",
            &[
                Auto(SPEAKERS),
                On("kitchen"),
                Polls(1),
                Level(SPEAKERS, 0.93),
                Polls(1),
                Default(SPEAKERS),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "430",
            &[
                Busy(SPEAKERS, true),
                On(SPEAKERS),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Off(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "2437",
            &[
                Busy(DESK, true),
                On(DESK),
                Level(DESK, 0.9),
                Polls(1),
                Off(DESK),
                Polls(4),
            ],
        ),
        (
            "239",
            &[
                Kill(true),
                Default(DESK),
                On(SPEAKERS),
                Level(SPEAKERS, 0.89),
                Polls(1),
                ReadFile,
                Busy(SPEAKERS, true),
                Stop,
                Polls(4),
                On(HEADSET),
                Polls(4),
            ],
        ),
        (
            "late read after a crash",
            &[
                On(SPEAKERS),
                Polls(2),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Kill(true),
                ReadFile,
                Polls(4),
                On(SPEAKERS),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1056",
            &[
                On(DESK),
                Unplug(SPEAKERS),
                Stop,
                Unplug(HEADSET),
                Unplug(DESK),
                On("kitchen"),
                PlugMoved,
                Polls(4),
            ],
        ),
        (
            "1521",
            &[
                Quit(true),
                Master(0.0),
                On(HEADSET),
                HoldFades,
                Off(HEADSET),
                Default(HEADSET),
                Level(HEADSET, 0.2),
                Polls(1),
                Polls(4),
            ],
        ),
        (
            "748",
            &[
                Busy(DESK, true),
                Off(SPEAKERS),
                On(DESK),
                Level(DESK, 0.9),
                Polls(1),
                Off(DESK),
                Polls(4),
            ],
        ),
        (
            "762",
            &[
                Default(DESK),
                HoldFades,
                On(DESK),
                Stop,
                On(DESK),
                Level(DESK, 0.0),
                Kill(false),
                Polls(4),
            ],
        ),
        (
            "1693",
            &[
                On(SPEAKERS),
                HoldFades,
                Off(SPEAKERS),
                On(SPEAKERS),
                Level(SPEAKERS, 0.35),
                Polls(1),
                Stop,
                Polls(4),
            ],
        ),
        (
            "2850",
            &[
                Busy(SPEAKERS, true),
                On("kitchen"),
                HoldFades,
                Stop,
                On("den"),
                Level(SPEAKERS, 0.07),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1172",
            &[
                Busy(HEADSET, true),
                Unplug(SPEAKERS),
                On(HEADSET),
                HoldFades,
                Stop,
                On(DESK),
                Level(HEADSET, 0.0),
                Off(HEADSET),
                Polls(4),
            ],
        ),
        (
            "2846",
            &[
                Kill(true),
                On(HEADSET),
                Busy(HEADSET, true),
                HoldFades,
                Stop,
                Start,
                Level(HEADSET, 0.0),
                Off(HEADSET),
                Polls(4),
            ],
        ),
        (
            "845",
            &[
                Kill(true),
                On(DESK),
                Level(DESK, 0.02),
                Kill(false),
                Default(DESK),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "855",
            &[
                Kill(true),
                On(DESK),
                Level(DESK, 0.74),
                Quit(true),
                On("den"),
                Kill(true),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1165",
            &[
                Kill(true),
                On(DESK),
                Level(DESK, 0.39),
                Kill(false),
                On(SPEAKERS),
                Level(DESK, 0.81),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1318",
            &[
                On(HEADSET),
                Quit(true),
                Level(HEADSET, 0.18),
                Polls(1),
                On(HEADSET),
                Quit(false),
                On(SPEAKERS),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1678",
            &[
                Quit(true),
                On(DESK),
                Level(DESK, 0.86),
                Polls(1),
                Quit(false),
                On("kitchen"),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1955",
            &[
                Auto(HEADSET),
                Quit(true),
                On(HEADSET),
                Level(HEADSET, 0.09),
                Polls(1),
                Quit(false),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "2851",
            &[
                Kill(true),
                On(HEADSET),
                Level(HEADSET, 0.03),
                Polls(1),
                Quit(false),
                On("den"),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1390 turned up",
            &[
                Start,
                Auto(DESK),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Kill(true),
                Kill(true),
                Polls(4),
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "1976",
            &[
                On("den"),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Kill(true),
                Kill(false),
                On("kitchen"),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "1976 told",
            &[
                On("den"),
                On(HEADSET),
                Polls(2),
                Level(HEADSET, 0.9),
                Polls(1),
                Kill(true),
                Kill(false),
                On("kitchen"),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "2385",
            &[
                Quit(true),
                Start,
                HoldFades,
                Stop,
                Start,
                ReadFile,
                Polls(4),
            ],
        ),
        (
            "20280",
            &[
                Start,
                Default(DESK),
                Level(SPEAKERS, 0.9),
                Polls(1),
                Kill(true),
                Kill(false),
                On(HEADSET),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "20317",
            &[
                Start,
                Kill(true),
                Level(SPEAKERS, 0.96),
                Polls(1),
                On(SPEAKERS),
                Kill(true),
                Quit(false),
                Polls(4),
                On(HEADSET),
                Polls(4),
                Stop,
                Polls(4),
            ],
        ),
        (
            "20999",
            &[
                Unplug(HEADSET),
                Unplug(SPEAKERS),
                DefaultNow(DESK),
                On(DESK),
                Unplug(DESK),
                PlugHeadset,
                Polls(4),
                Polls(8),
            ],
        ),
        (
            "21133",
            &[
                Unplug(HEADSET),
                On(DESK),
                Unplug(DESK),
                Unplug(SPEAKERS),
                PlugHeadset,
                Polls(4),
                Polls(8),
            ],
        ),
        (
            "21135",
            &[
                Start,
                Level(SPEAKERS, 0.13),
                Polls(1),
                Off(SPEAKERS),
                Start,
                DefaultNow(SPEAKERS),
                On(SPEAKERS),
                Fine(200),
                Stop,
                Fine(100),
            ],
        ),
        (
            "21846",
            &[
                Start,
                Default(SPEAKERS),
                Level(SPEAKERS, 0.53),
                Polls(1),
                Off(SPEAKERS),
                Default(HEADSET),
                Polls(4),
            ],
        ),
        (
            "21851",
            &[
                Master(50.0),
                Auto("den"),
                DenAway(true),
                Row("den", 17.0),
                Kill(false),
                DenAway(false),
                Polls(4),
            ],
        ),
        (
            "21851 no kill",
            &[
                Master(50.0),
                Auto("den"),
                DenAway(true),
                Row("den", 17.0),
                DenAway(false),
                Polls(4),
            ],
        ),
        (
            "22757 default stays",
            &[
                On(DESK),
                NewZone(DESK),
                Unplug(DESK),
                ZoneVolume(59.0),
                PlugMovedQuietly,
                Fine(100),
            ],
        ),
        (
            "22757 zone first, default stays",
            &[
                On(DESK),
                NewZone(DESK),
                ZoneVolume(59.0),
                Polls(2),
                Unplug(DESK),
                PlugMovedQuietly,
                Fine(100),
            ],
        ),
        (
            "22757",
            &[
                On(DESK),
                NewZone(DESK),
                ZoneVolume(20.0),
                Polls(2),
                Unplug(DESK),
                PlugMoved,
                Fine(50),
            ],
        ),
        (
            "22757 zone turned while it is out",
            &[
                On(DESK),
                NewZone(DESK),
                Unplug(DESK),
                ZoneVolume(20.0),
                PlugMoved,
                Fine(50),
            ],
        ),
        (
            "22215",
            &[
                Busy(SPEAKERS, true),
                Start,
                Level(SPEAKERS, 0.2),
                Off(SPEAKERS),
                Busy(SPEAKERS, false),
                Polls(4),
            ],
        ),
        (
            "22620",
            &[
                Start,
                Level(SPEAKERS, 0.1),
                Polls(1),
                Busy(SPEAKERS, true),
                Off(SPEAKERS),
                Polls(4),
            ],
        ),
        (
            "away, another asks for a code at the launch",
            &[
                Off(SPEAKERS),
                On("den"),
                Start,
                Connects("den"),
                Polls(8),
                Auto("loft"),
                DenFar,
                Loft {
                    asks: true,
                    now: false,
                },
                Quit(false),
                Polls(120),
                Stop,
                Polls(4),
            ],
        ),
        (
            "away, another joins by itself and refuses",
            &[
                On("den"),
                Start,
                Connects("den"),
                Polls(8),
                Auto("loft"),
                DenFar,
                Quit(false),
                Loft {
                    asks: false,
                    now: true,
                },
                Polls(2),
                Refuses("loft"),
                Polls(120),
                Stop,
                Polls(4),
            ],
        ),
        (
            "away, another joins by itself, plays and refuses",
            &[
                On("den"),
                Start,
                Connects("den"),
                Polls(8),
                Auto("loft"),
                DenFar,
                Quit(false),
                Loft {
                    asks: false,
                    now: true,
                },
                Polls(2),
                Connects("loft"),
                Polls(20),
                Refuses("loft"),
                Polls(120),
                Stop,
                Polls(4),
            ],
        ),
        (
            "away, an output comes on by itself and does not open",
            &[
                On("den"),
                Start,
                Connects("den"),
                Polls(8),
                Auto(DESK),
                Unplug(DESK),
                DenFar,
                Quit(false),
                Shut(DESK),
                Plug(DESK),
                Polls(120),
                Stop,
                Polls(4),
            ],
        ),
        (
            "another asks for a code after a Stop",
            &[
                On(SPEAKERS),
                Start,
                Polls(4),
                Stop,
                Auto("loft"),
                Loft {
                    asks: true,
                    now: true,
                },
                Polls(8),
            ],
        ),
        (
            "another asks for a code after a launch",
            &[
                On(SPEAKERS),
                Start,
                Polls(4),
                Auto("loft"),
                Quit(false),
                Polls(4),
                Loft {
                    asks: true,
                    now: true,
                },
                Polls(8),
            ],
        ),
        (
            "another joins by itself after a launch",
            &[
                On(SPEAKERS),
                Start,
                Polls(4),
                Auto("loft"),
                Quit(false),
                Polls(4),
                Loft {
                    asks: false,
                    now: true,
                },
                Polls(2),
                Connects("loft"),
                Polls(8),
            ],
        ),
    ];
    let only = std::env::var("AUDIOSYNC_SCENES").unwrap_or_default();
    let asked = |name: &str| only.is_empty() || only.split('|').any(|part| name.contains(part));
    for (name, acts) in scenes.iter().filter(|(name, _)| asked(name)) {
        for linux in [false, true] {
            play_scene(name, linux, acts);
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % end
    }

    /// A volume, a zone or a switch.
    fn act(&mut self) -> Act {
        let ids = [SPEAKERS, HEADSET, DESK, "den", "kitchen"];
        let id = ids[self.below(5) as usize];
        let to = if self.below(8) == 0 {
            0.0
        } else {
            (1 + self.below(100)) as f64
        };
        match self.below(16) {
            0..5 => Act::Row(id, to),
            5..7 => Act::Master(to),
            7..8 => Act::NewZone(id),
            8..10 => Act::JoinZone(id),
            10..12 => Act::ZoneVolume(to),
            12..15 => Act::On(id),
            _ => Act::Off(id),
        }
    }
}

/// What each speaker is sent, as its volume times the master.
#[derive(Default)]
struct Heard {
    airplay: (f64, f64),
    cast: (f64, f64),
    now: std::collections::BTreeMap<String, f64>,
    all: std::collections::BTreeMap<String, Vec<f64>>,
}

impl Heard {
    fn take(&mut self) {
        for (what, gain) in SENT.take() {
            let who = match what.as_str() {
                "airplay volume" => {
                    self.airplay.0 = gain;
                    "airplay"
                }
                "airplay master" => {
                    self.airplay.1 = gain;
                    "airplay"
                }
                "cast volume" => {
                    self.cast.0 = gain;
                    "cast"
                }
                "cast master" => {
                    self.cast.1 = gain;
                    "cast"
                }
                what => match what.strip_prefix("gain ") {
                    Some(id) => id,
                    None => continue,
                },
            };
            let gain = match who {
                "airplay" => self.airplay.0 * self.airplay.1,
                "cast" => self.cast.0 * self.cast.1,
                _ => gain,
            };
            self.now.insert(who.to_owned(), gain);
            self.all.entry(who.to_owned()).or_default().push(gain);
        }
    }
}

/// Reads the file late after `acts`: how far each speaker jumps above both
/// what it had before and what it ends at.
fn read_late(label: &str, linux: bool, acts: &[Act]) -> bool {
    let version = env!("CARGO_PKG_VERSION");
    let dir = test_dir(&format!("late-{label}-{linux}"));
    let mut scene = scene_in(&dir, linux);
    scene.launch();
    aged(scene.app(), 1);
    let first = || Heard {
        airplay: (0.0, 1.0),
        cast: (0.0, 1.0),
        ..Heard::default()
    };
    let mut heard = first();
    for act in acts {
        let zoned = !scene.app().snapshot().zones.is_empty();
        match act {
            Act::NewZone(_) if zoned => continue,
            Act::JoinZone(_) | Act::ZoneVolume(_) if !zoned => continue,
            _ => {}
        }
        scene.act(*act);
        if matches!(act, Act::Kill(_) | Act::Quit(_)) {
            heard = first();
        }
        heard.take();
        show_default(scene.app());
    }
    aged(scene.app(), 1);
    heard.take();
    let playing = scene.app().audio_mut().playing_ids();
    heard
        .now
        .retain(|who, _| !who.starts_with('{') || playing.contains(who));
    if scene.app().audio_mut().enabled_airplay().is_empty() {
        heard.now.remove("airplay");
    }
    if scene.app().audio_mut().cast_enabled().is_none() {
        heard.now.remove("cast");
    }
    let before = heard.now.clone();
    heard.all.clear();
    scene.act(Act::ReadFile);
    heard.take();
    let mut jumps = false;
    for (who, sent) in &heard.all {
        let was = before.get(who).copied().unwrap_or(0.0);
        let end = sent.last().copied().unwrap_or(0.0);
        let most = sent.iter().copied().fold(0.0, f64::max);
        let kept = was.max(end);
        let kind = if most > kept + 1e-4 { "JUMP" } else { "READ" };
        jumps |= kind == "JUMP";
        let db = 20.0 * (most.max(1e-9) / kept.max(1e-9)).log10();
        let sent: Vec<String> = sent.iter().map(|gain| format!("{gain:.4}")).collect();
        println!(
            "{kind} {version} {label}, linux {linux}, {who}: {db:+.1} dB, before {was:.4}, \
             sent {sent:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    jumps
}

/// No speaker is sent more than it had or than it ends at while a file read
/// late is taken in.
#[test]
fn no_speaker_jumps_while_a_late_file_is_taken_in() {
    use Act::*;
    let asked = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let from: u64 = asked("AUDIOSYNC_ORDERS_FROM").unwrap_or(0);
    let count: u64 = asked("AUDIOSYNC_ORDERS").unwrap_or(3000);
    assert!(count > 0, "no order asked for");
    QUIET.set(true);
    let named: [(&str, &[Act]); 6] = [
        (
            "5330",
            &[
                Row("den", 0.0),
                Polls(1),
                Quit(true),
                On("den"),
                NewZone(DESK),
                ZoneVolume(0.0),
                JoinZone("den"),
            ],
        ),
        (
            "5330-output",
            &[
                Row(HEADSET, 0.0),
                Polls(1),
                Quit(true),
                On(HEADSET),
                NewZone(DESK),
                ZoneVolume(0.0),
                JoinZone(HEADSET),
            ],
        ),
        (
            "5330-cast",
            &[
                Row("kitchen", 0.0),
                Polls(1),
                Quit(true),
                On("kitchen"),
                NewZone(DESK),
                ZoneVolume(0.0),
                JoinZone("kitchen"),
            ],
        ),
        (
            "quiet-row-loud-master",
            &[Row("den", 10.0), Polls(1), Quit(true), On("den")],
        ),
        (
            "quiet-zone-loud-row",
            &[
                NewZone("den"),
                ZoneVolume(5.0),
                Row("den", 5.0),
                Polls(1),
                Quit(true),
                On("den"),
            ],
        ),
        (
            "loud-master-quiet-row",
            &[
                Row("den", 10.0),
                Master(100.0),
                Polls(1),
                Quit(true),
                Master(20.0),
                On("den"),
            ],
        ),
    ];
    let mut jumps = Vec::new();
    for (label, acts) in named {
        for linux in [false, true] {
            if read_late(label, linux, acts) {
                jumps.push(label.to_owned());
            }
        }
    }
    for seed in from..from + count {
        let mut random = Random(seed);
        let linux = random.below(2) == 0;
        let mut acts: Vec<Act> = (0..3 + random.below(6)).map(|_| random.act()).collect();
        acts.push(Polls(1));
        acts.push(if random.below(2) == 0 {
            Kill(true)
        } else {
            Quit(true)
        });
        acts.extend((0..1 + random.below(6)).map(|_| random.act()));
        if read_late(&seed.to_string(), linux, &acts) {
            println!("ACTS {} {seed}: {acts:?}", env!("CARGO_PKG_VERSION"));
            jumps.push(seed.to_string());
        }
    }
    println!("JUMPS {} in {count} orders: {jumps:?}", jumps.len());
    assert!(
        jumps.is_empty(),
        "a speaker jumps while a late file is taken in"
    );
}

impl Random {
    /// Few levels, so the user often sets one an output had before.
    fn level(&mut self) -> f32 {
        [0.0, 0.1, 0.3, 0.6, 0.7, 0.9][self.below(6) as usize]
    }

    /// What `scene` can do with its own outputs now.
    fn output_act(&mut self, scene: &Scene) -> Act {
        let ids = [SPEAKERS, HEADSET, DESK, DESK_MOVED];
        let id = ids[self.below(4) as usize];
        let here = scene.here.contains(&id);
        let gone = scene.gone.iter().any(|one| one.id == id);
        let desk = scene.here.contains(&DESK) || scene.here.contains(&DESK_MOVED);
        match self.below(36) {
            0..5 if here => Act::Level(id, self.level()),
            5..7 if here => Act::Slider(id, f64::from(self.level())),
            7..11 if here => Act::On(id),
            11..14 if here => Act::Off(id),
            14..16 => Act::Start,
            16..19 => Act::Stop,
            19..21 if here && id != DESK_MOVED => Act::Unplug(id),
            21..24 if gone => Act::PlugAt(id, self.level()),
            24..26 if desk => Act::Port(self.level()),
            26..28 if here => Act::DefaultNow(id),
            28 => Act::Kill(false),
            29 => Act::KillFading(false),
            30 => Act::Quit(false),
            31 => Act::On("den"),
            32 => Act::Off("den"),
            33 => Act::KeyDown,
            _ => Act::Polls(4),
        }
    }
}

/// The same orders in every version, to be compared line by line.
#[test]
fn outputs_that_stop_leave_and_return() {
    let asked = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let from: u64 = asked("AUDIOSYNC_ORDERS_FROM").unwrap_or(0);
    let count: u64 = asked("AUDIOSYNC_ORDERS").unwrap_or(20);
    let version = env!("CARGO_PKG_VERSION");
    QUIET.set(true);
    for seed in from..from + count {
        let mut random = Random(seed);
        let linux = random.below(2) == 0;
        let dir = test_dir(&format!("same-{seed}"));
        let mut scene = scene_in(&dir, linux);
        scene.launch();
        aged(scene.app(), 1);
        for at in 0..14 {
            let act = if at == 13 {
                Act::Polls(20)
            } else {
                random.output_act(&scene)
            };
            CHOSEN.take();
            PLUGGED_IN.take();
            SENT.take();
            let stood = scene.fake.0.borrow().console.clone().unwrap_or_default();
            scene.act(act);
            let mut ms = 0;
            if random.below(3) > 0 {
                let looks = 1 + random.below(20) as u32;
                fine(scene.app(), looks);
                ms = looks * 20;
            }
            show_default(scene.app());
            let now = scene.fake.0.borrow().console.clone().unwrap_or_default();
            let plugged = PLUGGED_IN.take().map(|id| {
                let name = id.rsplit('.').next().unwrap_or(&id);
                format!("an output is plugged in, the system chooses {name}: the rig's own move")
            });
            let moved: Vec<String> = plugged.into_iter().chain(CHOSEN.take()).collect();
            println!(
                "WHO {version} {seed} {linux} {at} {act:?}: {stood} to {now}, unread {}, moved by [{}]",
                scene.held,
                moved.join(" then ")
            );
            let sent = [SENT_AT_QUIT.take(), SENT_AT_KILL.take(), SENT.take()].concat();
            let put: Vec<(&str, f64)> = sent
                .iter()
                .filter(|(what, _)| what.starts_with("level "))
                .map(|(what, to)| (what.rsplit(['.', ' ']).next().unwrap_or(what), *to))
                .collect();
            println!("PUT {version} {seed} {linux} {at} {put:?}, {ms} ms after the act");
            let network = scene.app().audio_mut().airplay_speakers();
            let network: Vec<String> = network
                .into_iter()
                .filter(|one| one.enabled && one.playing)
                .map(|one| one.id.to_string())
                .collect();
            println!("NETWORK {version} {seed} {linux} {at} plays on {network:?}");
            let ids = [SPEAKERS, HEADSET, DESK, DESK_MOVED];
            let levels = ids.map(|id| level(scene.app(), id));
            let console = scene.fake.0.borrow().console.clone().unwrap_or_default();
            let audio = scene.app().audio_mut();
            let playing = audio.playing_ids();
            let gains: Vec<(String, f32)> = playing
                .iter()
                .map(|id| {
                    let gain = audio.playing_params(id).map_or(-1.0, |params| params.gain);
                    (id.clone(), gain)
                })
                .collect();
            let running = audio.running_source().is_some();
            let on = on(scene.app());
            println!(
                "SAME {version} {seed} {linux} {at} {act:?}: {levels:?} {console} {playing:?} on {on:?} gains {gains:?} running {running}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Two random orders look by look: as drawn, on the other system, without the
/// quit, and with the den switched on again before the last speaker goes off,
/// which then connects or, as in the others, never does.
#[test]
fn orders_traced() {
    QUIET.set(true);
    let version = env!("CARGO_PKG_VERSION");
    let orders = [
        (133, "as drawn"),
        (133, "on Windows"),
        (133, "no quit"),
        (133, "no quit, on Windows"),
        (133, "den on again"),
        (133, "den on again and connected"),
        (99, "as drawn"),
    ];
    for (at, (seed, how)) in orders.into_iter().enumerate() {
        let mut random = Random(seed);
        let linux = random.below(2) == 0 && !how.contains("on Windows");
        let dir = test_dir(&format!("traced-{at}"));
        println!("ORDER {version} {seed} {how}, linux {linux}");
        TRACED.set(Some((dir.join("traced.log"), 0)));
        let mut scene = scene_in(&dir, linux);
        scene.launch();
        aged(scene.app(), 1);
        for at in 0..14 {
            let act = if at == 13 {
                Act::Polls(120)
            } else {
                random.output_act(&scene)
            };
            if how.starts_with("den on again") && at == 12 {
                println!("ACT {version} {seed} {how} On(den)");
                scene.act(Act::On("den"));
                aged(scene.app(), 2);
                if how.ends_with("connected") {
                    println!("ACT {version} {seed} {how} den connects");
                    scene.sender.state(&scene.den, SpeakerState::Playing);
                    aged(scene.app(), 8);
                }
            }
            println!("ACT {version} {seed} {how} {at} {act:?}");
            if !how.starts_with("no quit") || !matches!(act, Act::Quit(_)) {
                scene.act(act);
            }
            trace(scene.app(), "after the act");
            if random.below(3) > 0 {
                let looks = 1 + random.below(20) as u32;
                fine(scene.app(), looks);
            }
            show_default(scene.app());
        }
        TRACED.set(None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Only the network speaker is on; the app quits and starts where that
/// speaker is out of reach, or is found and refuses.
/// How long until the computer sounds as before Start, on the speakers at 0.3.
fn back_after(scene: &mut Scene) -> Option<u32> {
    for ms in (0..=1000).step_by(20) {
        show_default(scene.app());
        let console = scene.fake.0.borrow().console.clone();
        let volume = level(scene.app(), SPEAKERS);
        let running = scene.app().audio_mut().running_source().is_some();
        if console.as_deref() == Some(SPEAKERS) && (volume - 0.3).abs() < 0.002 && !running {
            return Some(ms);
        }
        scene.act(Act::Fine(1));
    }
    None
}

#[test]
fn laptop_elsewhere() {
    // With a speaker playing: an output, then one on the network.
    let ordinary = |linux: bool, network: bool| {
        let dir = test_dir(&format!("ordinary-{linux}-{network}"));
        let mut scene = scene_in(&dir, linux);
        scene.launch();
        aged(scene.app(), 1);
        if network {
            scene.act(Act::On("den"));
            scene.act(Act::Off(SPEAKERS));
            scene.sender.state(&scene.den, SpeakerState::Playing);
        }
        scene.act(Act::Start);
        scene.act(Act::Polls(8));
        assert!(scene.fake.0.borrow().console.as_deref() == Some(CABLE));
        scene.act(Act::Stop);
        let back = back_after(&mut scene);
        let _ = std::fs::remove_dir_all(dir);
        back
    };
    QUIET.set(true);
    let version = env!("CARGO_PKG_VERSION");
    let hows = [
        "out of reach, Start",
        "out of reach, only launched",
        "refuses, Start",
        "refuses, its row off in the end, Start",
        "asks for a password, Start",
        "out of reach, another asking for a code set to connect by itself, only launched",
        "out of reach, another joins by itself and refuses later, only launched",
    ];
    let mut red = Vec::new();
    for (at, how) in hows.into_iter().enumerate() {
        for linux in [false, true] {
            let dir = test_dir(&format!("elsewhere-{at}-{linux}"));
            println!("ORDER {version} {how}, linux {linux}");
            TRACED.set(Some((dir.join("traced.log"), 0)));
            let mut scene = scene_in(&dir, linux);
            scene.loft = how.contains("asking").then(|| loft(true));
            scene.launch();
            aged(scene.app(), 1);
            if how.contains("another") {
                scene.act(Act::Auto("loft"));
            }
            let act = |scene: &mut Scene, act: Act| {
                println!("ACT {version} {how} {act:?}");
                scene.act(act);
                show_default(scene.app());
                trace(scene.app(), "after the act");
            };
            act(&mut scene, Act::On("den"));
            for output in [SPEAKERS, HEADSET, DESK] {
                act(&mut scene, Act::Off(output));
            }
            scene.sender.state(&scene.den, SpeakerState::Playing);
            act(&mut scene, Act::Polls(8));
            scene.den_far = how.starts_with("out of reach");
            act(&mut scene, Act::Quit(false));
            if how.ends_with("Start") {
                act(&mut scene, Act::Start);
            }
            let kind = if how.starts_with("asks") {
                ErrorKind::PasswordRequired
            } else {
                ErrorKind::Unreachable
            };
            if !scene.den_far {
                // The first try, then the retries at 1 s and 3 s.
                for wait in [2, 4, 1] {
                    scene.sender.fail(&scene.den, kind);
                    act(&mut scene, Act::Polls(wait));
                    if kind.needs_user() {
                        break;
                    }
                }
            }
            if how.contains("later") {
                let (asks, now) = (false, true);
                act(&mut scene, Act::Loft { asks, now });
                act(&mut scene, Act::Polls(2));
                act(&mut scene, Act::Connects("loft"));
                act(&mut scene, Act::Polls(20));
                act(&mut scene, Act::Refuses("loft"));
            }
            act(&mut scene, Act::Polls(120));
            // Before Start the speakers are the default, at 0.3.
            let sounds = |scene: &mut Scene, when: &str| {
                let console = scene.fake.0.borrow().console.clone();
                let volume = level(scene.app(), SPEAKERS);
                let running = scene.app().audio_mut().running_source().is_some();
                let as_before = console.as_deref() == Some(SPEAKERS)
                    && (volume - 0.3).abs() < 0.002
                    && !running;
                println!(
                    "HEARD {version} {how}, linux {linux}, {when}: default {console:?}, \
                     speakers at {volume}, running {running}, as before Start {as_before}"
                );
                as_before
            };
            let before = sounds(&mut scene, "a minute on");
            if how.contains("another") && !before {
                red.push(format!("{how}, linux {linux}: silent a minute on"));
            }
            if how.contains("its row off") {
                act(&mut scene, Act::Off("den"));
                sounds(&mut scene, "right after its row is off");
                act(&mut scene, Act::Polls(1));
                sounds(&mut scene, "a look after its row is off");
                println!(
                    "HEARD {version} {how}, linux {linux}: on {:?}",
                    on(scene.app())
                );
            }
            act(&mut scene, Act::Stop);
            let back = back_after(&mut scene);
            let (local, network) = (ordinary(linux, false), ordinary(linux, true));
            println!(
                "HEARD {version} {how}, linux {linux}: as before Start {back:?} ms after a Stop; \
                 after an ordinary one {local:?} with an output playing, {network:?} with one \
                 on the network"
            );
            if back.is_none_or(|back| back > 500 || network.is_none_or(|network| back > network)) {
                red.push(format!(
                    "{how}, linux {linux}: the sound is back too late after a Stop"
                ));
            }
            act(&mut scene, Act::Polls(8));
            act(&mut scene, Act::Off("den"));
            act(&mut scene, Act::Polls(4));
            TRACED.set(None);
            let _ = std::fs::remove_dir_all(dir);
        }
    }
    for line in &red {
        println!("RED {version} {line}");
    }
    assert!(red.is_empty(), "{} red", red.len());
}

/// The desk goes from port to port, or another one like it is plugged in: on
/// or off, row, gain and volume of each port, to be the same in every version.
#[test]
fn ports_a_speaker_moves_between() {
    use Act::*;
    QUIET.set(true);
    let version = env!("CARGO_PKG_VERSION");
    let set = [
        On(DESK_MOVED),
        Row(DESK_MOVED, 80.0),
        Level(DESK_MOVED, 0.5),
        Polls(4),
    ];
    let to_second = [&[PortTo(DESK_MOVED)][..], &set].concat();
    let cases = [
        (
            "1 on at 80 in port 2, back to port 1",
            [&to_second[..], &[PortTo(DESK)]].concat(),
        ),
        (
            "2 on at 80 in port 2, on to port 3",
            [&to_second[..], &[PortTo(DESK_THIRD)]].concat(),
        ),
        (
            "3 another one like it plugged in beside it",
            [&[Unplug(DESK), Plug(DESK), Another][..], &set].concat(),
        ),
        (
            "3 another one like it plugged in once it is gone",
            [&[Unplug(DESK), Plug(DESK)][..], &to_second].concat(),
        ),
    ];
    for (at, (case, moves)) in cases.iter().enumerate() {
        for earlier in [false, true] {
            for (linux, streams) in [(false, false), (false, true), (true, false), (true, true)] {
                let dir = test_dir(&format!("ports-{at}-{earlier}-{linux}-{streams}"));
                let mut scene = scene_in(&dir, linux);
                let mut acts = vec![Off(SPEAKERS), Polls(4)];
                if earlier {
                    acts.push(Quit(false));
                }
                if streams {
                    acts.extend([On(SPEAKERS), Start, Polls(4)]);
                }
                for step in moves {
                    acts.push(*step);
                    if !streams && matches!(step, On(_)) {
                        acts.extend([Stop, Polls(4)]);
                    }
                }
                acts.extend([Polls(4), Stop, Polls(8)]);
                scene.launch();
                aged(scene.app(), 1);
                for act in acts {
                    scene.act(act);
                    show_default(scene.app());
                    let here = scene.here.clone();
                    let audio = scene.app().audio_mut();
                    let running = audio.running_source().is_some();
                    let mut ports = Vec::new();
                    for port in [DESK, DESK_MOVED, DESK_THIRD] {
                        if !here.contains(&port) {
                            continue;
                        }
                        let own = audio.policy.settings(port);
                        let gain = audio.playing_params(port).map_or(0.0, |params| params.gain);
                        let read = audio.driver_mut().endpoint_volume(port).unwrap().level;
                        ports.push(format!(
                            "{} on {} row {} gain {gain:.4} volume {read:.3}",
                            port.rsplit('.').next().unwrap(),
                            own.enabled,
                            own.volume
                        ));
                    }
                    println!(
                        "LEVEL {version} ports {case}, earlier run {earlier}, streams {streams}, \
                         linux {linux}, {act:?}: running {running}, {ports:?}"
                    );
                }
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

/// A plain day: the volume set in the session, a Stop, then a Start again.
/// `same_ends.py` fails on any line that differs from 0.9.4.
#[test]
fn a_plain_day() {
    use crate::ui_model::MasterSource;
    use crate::volume_keys::{VolumeKey, master_after};
    QUIET.set(true);
    let version = env!("CARGO_PKG_VERSION");
    let ways = [
        "the row's System slider",
        "the output's volume in the system",
        "the volume keys, their switch on",
        "the volume keys, their switch off",
    ];
    for (before, set) in [(0.93_f32, 0.2_f32), (0.2, 0.93)] {
        for (at, way) in ways.into_iter().enumerate() {
            for linux in [false, true] {
                let dir = test_dir(&format!("plain-{at}-{linux}-{set}"));
                let mut scene = scene_in(&dir, linux);
                scene.levels[0].1 = before;
                scene.launch();
                scene.act(Act::On(SPEAKERS));
                scene.act(Act::Polls(1));
                let mut told = 0;
                let mut tell = |scene: &mut Scene, when: &str| {
                    show_default(scene.app());
                    let console = scene.fake.0.borrow().console.clone().unwrap_or_default();
                    let own = level(scene.app(), SPEAKERS);
                    let cable = level(scene.app(), CABLE);
                    let master = scene.app().snapshot().master_volume;
                    let audio = scene.app().audio_mut();
                    let running = audio.running_source().is_some();
                    let gain = audio.playing_params(SPEAKERS).map(|params| params.gain);
                    told += 1;
                    println!(
                        "LEVEL {version} day, {way}, {before} then {set}, linux {linux}, {told}, {when}: \
                         speakers at {own:.3}, streams {running}, gain {gain:?}, \
                         default {console}, cable at {cable:.3}, Master {master:.0}"
                    );
                };
                tell(&mut scene, "before Start");
                scene.act(Act::Start);
                tell(&mut scene, "at Start");
                scene.act(Act::Polls(120));
                tell(&mut scene, "a minute on");
                // Linux takes no keys: there they are always the system's.
                let taken = at == 2 && !linux;
                match at {
                    0 => scene.act(Act::Slider(SPEAKERS, f64::from(set))),
                    1 => scene.act(Act::Told(SPEAKERS, set)),
                    _ => {
                        let key = if set < before {
                            VolumeKey::Down
                        } else {
                            VolumeKey::Up
                        };
                        for _ in 0..12 {
                            let console = scene.fake.0.borrow().console.clone().unwrap();
                            if taken {
                                let master = scene.app().snapshot().master_volume;
                                let to = master_after(key, master, 50.0);
                                Backend::set_master_volume_by(scene.app(), to, MasterSource::Key);
                                scene.act(Act::Polls(1));
                                continue;
                            }
                            let step = if set < before { -0.0625 } else { 0.0625 };
                            let to = (level(scene.app(), &console) + step).clamp(0.0, 1.0);
                            scene.app().audio_mut().set_output_level(&console, to);
                            scene.act(Act::Polls(1));
                        }
                        let console = scene.fake.0.borrow().console.clone().unwrap();
                        let reached = if taken {
                            "AudioSync's Master"
                        } else {
                            console.as_str()
                        };
                        println!(
                            "LEVEL {version} day, {way}, linux {linux}: 12 presses reach {reached}"
                        );
                    }
                }
                tell(&mut scene, "just set");
                scene.act(Act::Polls(120));
                tell(&mut scene, "another minute on");
                scene.act(Act::Stop);
                tell(&mut scene, "at Stop");
                for _ in 0..10 {
                    scene.act(Act::Polls(1));
                    tell(&mut scene, "after Stop, half a second more");
                }
                scene.act(Act::Start);
                tell(&mut scene, "at the next Start");
                scene.act(Act::Polls(10));
                tell(&mut scene, "5 s into it");
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

/// An output is set after its row went off, and the app is killed in the fade
/// with its settings file held. 0.34 is set last; `found` is from before Start.
#[test]
fn a_volume_set_in_a_fade_before_a_kill() {
    use Act::*;
    QUIET.set(true);
    let version = env!("CARGO_PKG_VERSION");
    let old = version == "0.9.4";
    let mut red = Vec::new();
    for found in [0.2_f32, 0.5] {
        for usb in [false, true] {
            for linux in [false, true] {
                let dir = test_dir(&format!("fade-kill-{found}-{usb}-{linux}"));
                let mut scene = scene_in(&dir, linux);
                scene.levels = [(SPEAKERS, 0.45), (HEADSET, 0.23), (DESK, 0.69)];
                scene.usb = usb;
                scene.launch();
                aged(scene.app(), 1);
                // On Linux the stream starts a look later.
                let looks = if linux { 3 } else { 0 };
                for act in [
                    Off(SPEAKERS),
                    DefaultNow(DESK),
                    Told(DESK, found),
                    On(DESK),
                    Polls(looks),
                    Off(DESK),
                    Told(DESK, 0.34),
                    KillFading(true),
                    ReadFile,
                    Polls(4),
                ] {
                    scene.act(act);
                    show_default(scene.app());
                    let own = level(scene.app(), DESK);
                    let console = scene.fake.0.borrow().console.clone().unwrap_or_default();
                    println!(
                        "FADE {version} found {found}, usb {usb}, linux {linux}, {act:?}: \
                         desk {own:.3}, default {console}"
                    );
                    let desk = format!("level {DESK}");
                    let sent: Vec<String> = SENT
                        .take()
                        .into_iter()
                        .filter(|(what, _)| *what == desk)
                        .map(|(_, to)| format!("{to:.3}"))
                        .collect();
                    println!(
                        "LEFT {version} found {found}, usb {usb}, linux {linux}, {act:?}: {sent:?}"
                    );
                }
                let own = level(scene.app(), DESK);
                let console = scene.fake.0.borrow().console.clone().unwrap_or_default();
                // S525: a late file lowers a level the app itself had noted, never raises one.
                let wanted = if found < 0.34 && !usb && !old {
                    found
                } else {
                    0.34
                };
                let plays = if old { CABLE } else { DESK };
                if (own - wanted).abs() > 0.002 || console != plays {
                    red.push(format!(
                        "found {found}, usb {usb}, linux {linux}: {own} on {console}, \
                         not {wanted} on {plays}"
                    ));
                }
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
    assert!(red.is_empty(), "{version}: {red:#?}");
}

/// One output on the app's own clock: its timer looks every 500 ms, its fade
/// ends after `fade` ms, both stand-ins, and a volume notice runs at once on
/// this version and waits for the look in 0.9.4.
struct Clock {
    scene: Scene,
    apps: Option<crate::audio::app_output::tests::Shared<crate::audio::app_output::tests::Fake>>,
    name: String,
    ms: u64,
    /// When the app changed the session, the time every line counts from.
    from: u64,
    look: u64,
    fade: u64,
    /// How often the default output was looked at, now and when he picked one.
    checks: (u64, u64),
    /// When the default output was looked at.
    checked: Vec<u64>,
    /// A key held down until this time, by this step, 30 times a second.
    key: Option<(u64, f32)>,
    /// A step of that key lands while the new session's capture opens.
    in_the_opening: bool,
    /// The app looks at everything as it is told of a volume.
    at_once: bool,
    /// The knob turns the output itself, the key what the system calls its default.
    knob: bool,
    last: f32,
    shown: Option<String>,
    follow: Option<u64>,
    seen: String,
    /// Each level the output read, from when, and whether the computer's own
    /// sound, the app or the copy is on it.
    levels: Vec<(u64, f32, String)>,
    started: Option<u64>,
    /// When its copy first played there, and the level it held as found then.
    copied: Option<(u64, Option<f64>)>,
    /// What the app wrote to the output since the change.
    writes: Vec<(u64, f64)>,
    /// The level before the Stop that ends the scene.
    before_stop: Option<f32>,
    /// How long the computer's own sound and the copy were both on the headset since his pick, in ms.
    both: u64,
    /// The computer's own sound is one app's, which plays on `app_on`; `aimed` is the output Linux holds it to.
    one_app: bool,
    aimed: Option<&'static str>,
    app_on: Option<String>,
    /// Each level, default and app's output the app sent, in order.
    sent: Vec<String>,
    /// What the app still holds after its first regular look since the change.
    first_look: Option<String>,
    /// When the app tried the speakers another app holds, and its polls left to the next try.
    tries: Vec<u64>,
    busy_left: u32,
    /// The clock's time of the app's own last look at where the one app plays, and what the app holds for it.
    app_looked: Option<u64>,
    app_checked: Option<Instant>,
    /// Each such look, and each poll that was due for one and left it due.
    app_looks: Vec<u64>,
    app_waits: Vec<u64>,
    /// When the one app's own sound came back from the silent output since the change.
    own_back: Option<u64>,
    /// The last moment a fade still ran.
    faded: u64,
    /// Each time the app began or ceased to read the headset as where he moved the sound, and by what.
    reads: Vec<(u64, bool, &'static str)>,
    /// Whether the app had read his change as each later act came.
    at_acts: Vec<(u64, String)>,
    /// When the system began to refuse a role.
    refused: Option<u64>,
    /// Each time an AirPlay speaker went on or off.
    network: Vec<(u64, bool)>,
    /// What each look found and what the app remembered after it.
    looks: Vec<(u64, String)>,
    /// An act long after the change, so no fade needs to run.
    twin: bool,
}

const PLAYER: u32 = 2000;
/// How often this version looks at the default output, in ms.
const EVERY_LOOK: u64 = ROUTING_INTERVAL.as_millis() as u64;
const PLAYER_KEY: &str = "app:2000:player.exe";
/// An app that was in a call and is paused.
const CALLER: u32 = 2001;

impl Clock {
    fn new(name: &str, linux: bool, found: f32, silent: bool, app: bool) -> Clock {
        FADE_TIME.set(None);
        NOW.set(0);
        DEFAULTS_READ.take();
        GIVEN_BACK.take();
        TRIES.set(0);
        WRITES.take();
        LAST_READ.take();
        STEP.set("the start".to_owned());
        let play = PLAY.get();
        let play = play.map_or(String::new(), |play| format!(", play {play}"));
        let dir = test_dir(&format!(
            "clock-{}-{linux}",
            name.replace([' ', ',', '.', ':'], "-")
        ));
        let mut scene = scene_in(&dir, linux);
        scene.levels[1].1 = found;
        if !silent {
            let mut fake = scene.fake.0.borrow_mut();
            fake.endpoints.retain(|one| one.id != CABLE);
        }
        if NO_DESK.take() {
            scene.here.retain(|one| *one != DESK);
            let mut fake = scene.fake.0.borrow_mut();
            fake.endpoints.retain(|one| one.id != DESK);
        }
        scene.launch();
        scene.app().audio_mut().add_app(PLAYER, "player.exe");
        // A change of the source asks the app's own log which streams it let go, not the machine's clock.
        let changes = [
            "source",
            "ThereAndBack",
            "ToSystem",
            "ToApp",
            "SourceRefused",
        ];
        let source = changes.iter().any(|change| name.contains(change));
        PLAY_LOG.set(None);
        if LOGGED.take() || source || PLAY.get().is_some() {
            let dir = test_dir(&format!("told-{}-{linux}", name.replace([' ', ','], "-")));
            let log = DebugLog::new(Some(dir.join(FILE_NAME)));
            scene.app().audio_mut().set_debug_log(log.clone());
            PLAY_LOG.set(Some((log, dir)));
        }
        let mut apps = None;
        if !linux {
            use crate::audio::app_output::tests as fakes;
            let calls = Calls::default();
            let processes = [(PLAYER, "player.exe"), (CALLER, "call.exe")];
            let processes = processes.map(|(pid, exe)| fakes::process(pid, exe));
            let fake = fakes::Shared(Arc::new(SyncRefCell::new(fakes::Fake::new(
                &calls, &processes,
            ))));
            let store = fakes::Shared(Arc::new(SyncRefCell::new(fakes::Store {
                calls: Arc::clone(&calls),
                record: None,
                failing: false,
            })));
            APP_DISK.set(Some(store.clone()));
            CALL_TOLD.take();
            let audio = scene.app().audio_mut();
            audio.set_app_output(Box::new(NotedApps(fake.clone())), Box::new(Saves(store)));
            apps = Some(fake);
        }
        aged(scene.app(), 20);
        if app {
            Backend::select_source(scene.app(), PLAYER_KEY);
        }
        // Only the outputs a scene switches on are on.
        for id in scene.here.clone() {
            scene.take(Act::Off(id));
        }
        let mut clock = Clock {
            scene,
            apps,
            name: format!("{name}{play}, {}", if linux { "Linux" } else { "Windows" }),
            ms: 0,
            from: 0,
            look: 500,
            fade: 20,
            checks: (0, 0),
            checked: Vec::new(),
            key: None,
            in_the_opening: false,
            at_once: false,
            knob: false,
            last: found,
            shown: None,
            follow: None,
            seen: String::new(),
            levels: Vec::new(),
            started: None,
            copied: None,
            writes: Vec::new(),
            before_stop: None,
            both: 0,
            one_app: false,
            aimed: None,
            app_on: None,
            sent: Vec::new(),
            first_look: None,
            tries: Vec::new(),
            busy_left: 0,
            app_looked: None,
            app_checked: None,
            app_looks: Vec::new(),
            app_waits: Vec::new(),
            own_back: None,
            faded: 0,
            reads: Vec::new(),
            at_acts: Vec::new(),
            refused: None,
            network: Vec::new(),
            looks: Vec::new(),
            twin: false,
        };
        clock.nothing_streams();
        assert!(on(clock.scene.app()).is_empty(), "{}", clock.name);
        // HEAD ONLY
        let polls = clock.scene.app().audio_mut().polls;
        Backend::follow_volumes(clock.scene.app());
        clock.at_once = clock.scene.app().audio_mut().polls != polls;
        // HEAD ONLY ENDS
        clock
    }

    /// A scene of a wait is judged only where one is.
    fn a_start_waits(&mut self) {
        let audio = self.scene.app().audio_mut();
        if audio.session.is_some() || audio.next_start.is_none() {
            println!(
                "UNMET {} {}: no start waits",
                env!("CARGO_PKG_VERSION"),
                self.name
            );
        }
    }

    /// A stream runs, with its copy on just these outputs.
    fn copy_is_on(&mut self, outputs: &[&str]) {
        let audio = self.scene.app().audio_mut();
        assert!(audio.session.is_some(), "{}: nothing streams", self.name);
        let playing = audio.playing_ids();
        for id in [SPEAKERS, HEADSET, DESK] {
            let there = playing.iter().any(|one| one == id);
            assert_eq!(
                there,
                outputs.contains(&id),
                "{}: {id} in {playing:?}",
                self.name
            );
        }
    }

    /// A stream runs, and that output has the copy or is kept off it as the app plays there.
    fn copy_or_held(&mut self, output: &str) -> &'static str {
        let audio = self.scene.app().audio_mut();
        assert!(audio.session.is_some(), "{}: nothing streams", self.name);
        let copy = audio.playing_ids().iter().any(|id| id == output);
        let held = audio.held_out().iter().any(|id| id == output);
        assert!(copy != held, "{}: copy {copy}, held {held}", self.name);
        if copy { "the copy plays" } else { "held out" }
    }

    fn nothing_streams(&mut self) {
        let audio = self.scene.app().audio_mut();
        let streams = audio.session.is_some() || audio.next_start.is_some();
        assert!(!streams, "{}: streams already", self.name);
    }

    fn stops(&mut self) {
        self.before_stop = Some(level(self.scene.app(), HEADSET));
        self.scene.take(Act::Stop);
        self.note();
        self.pass(3000);
    }

    fn console(&self) -> String {
        self.scene
            .fake
            .0
            .borrow()
            .console
            .clone()
            .unwrap_or_default()
    }

    /// He sets the output itself, or the default by a key.
    fn turn(&mut self, to: f32) {
        fades_at_an_act(self.scene.app(), &format!("he sets {to}"));
        self.scene.app().audio_mut().set_output_level(HEADSET, to);
        self.last = to;
        self.tell();
    }

    fn tell(&mut self) {
        self.note();
        // HEAD ONLY
        self.scene.hold_clock();
        if self.at_once && self.in_the_opening && self.key.is_some() {
            self.scene.app().audio_mut().follow_volumes();
            self.open_under_the_key();
        }
        Backend::follow_volumes(self.scene.app());
        self.scene.hold_clock();
        self.note();
        // HEAD ONLY ENDS
    }

    fn source(&mut self, key: &str) {
        fades_at_an_act(self.scene.app(), &format!("he picks {key}"));
        WRITTEN.set([0; 4]);
        let gone = let_go();
        self.scene.hold_clock();
        let ended = self.scene.app().audio_mut().retiring.iter();
        let ended = ended.filter(|one| one.session.is_some());
        let due = ended.filter(|one| one.since.elapsed() >= Duration::from_millis(30));
        let due = due.count();
        let audio = self.scene.app().audio_mut();
        let feeds = audio.feed.as_ref().is_some_and(|feed| !feed.is_free())
            || audio.cast.as_ref().is_some_and(|cast| !cast.is_free());
        // A stream that plays nowhere and feeds no sender has nothing to fade, so it goes as it ends.
        let silent = audio.session.as_ref();
        let silent = silent.is_some_and(|one| one.outputs.is_empty()) && !feeds;
        let due = due + usize::from(silent);
        let volumes = audio.volume_record();
        let captures = Arc::new(SyncRefCell::new(Vec::new()));
        audio.log_captures_to(&captures);
        COUNTED.set(Some(Counted {
            before: (volumes.reads().len(), volumes.writes().len()),
            captures,
            volumes,
            began: Instant::now(),
            started: None,
        }));
        // With outputs set slowly, a stream let go inside the change is what the row plays.
        let still = (setting_takes() == 0).then(Still::now);
        Backend::select_source(self.scene.app(), key);
        drop(still);
        let counted = COUNTED.take().expect("counted since the act");
        let took = counted.began.elapsed().as_millis();
        let waits = !counted
            .captures
            .borrow()
            .iter()
            .any(|one| one.starts_with("capture "));
        // With no call after the start its moment is not told, so the whole change is.
        let (work, ms) = counted.started.unwrap_or((counted.work(), took));
        if !played_before() {
            let audio = self.scene.app().audio_mut();
            let next = match (audio.session.is_some(), audio.next_start.is_some()) {
                (true, _) => "starts at once",
                (false, true) => "waits",
                (false, false) => "is none",
            };
            println!(
                "SOURCE {} {} | to {key}: {}, {ms} ms for real, the next stream {next}",
                env!("CARGO_PKG_VERSION"),
                self.name,
                worked(work)
            );
            println!(
                "WHOLE CHANGE {} {} | to {key}: {}, {took} ms for real, the start told {}",
                env!("CARGO_PKG_VERSION"),
                self.name,
                worked(counted.work()),
                waits || counted.started.is_some()
            );
            // HEAD ONLY
            let own = self.scene.app().audio_mut().system_master.system_volume;
            println!("SHIPPED {}: Master is the system's volume {own}", self.name);
            // HEAD ONLY ENDS
        }
        // A stream with no output of its own is let go 30 ms after its end.
        let quick = ms < 30 || !waits && counted.started.is_none();
        let gone = let_go().zip(gone).map(|(after, before)| after - before);
        if let Some(gone) = gone
            && !played_before()
        {
            println!(
                "LET GO {} {} | to {key}: {gone} streams by the app's own log, {due} due before the change, {ms} ms for real",
                env!("CARGO_PKG_VERSION"),
                self.name
            );
        }
        self.premise(
            gone.map_or(quick, |gone| gone <= due) || setting_takes() > 0,
            "the machine's own clock let a stream go inside the change of the source",
        );
    }

    fn press(&mut self, step: f32) {
        fades_at_an_act(self.scene.app(), &format!("a key's step of {step}"));
        let id = if self.knob {
            HEADSET.to_owned()
        } else {
            self.console()
        };
        let to = (level(self.scene.app(), &id) + step).clamp(0.02, 1.0);
        self.scene.app().audio_mut().set_output_level(&id, to);
        if id == HEADSET {
            self.last = to;
        }
    }

    fn pick_default(&mut self) {
        fades_at_an_act(self.scene.app(), "he picks the default");
        self.scene.configured.store(true, Ordering::Relaxed);
        all_on(&self.scene.fake, HEADSET);
        self.scene.app().audio_mut().set_default_output(HEADSET);
        self.checks.1 = self.checks.0;
        self.both = 0;
        self.note();
    }

    fn note(&mut self) {
        let read = level(self.scene.app(), HEADSET);
        let console = self.console();
        let app = self.apps.as_ref().map_or_else(
            || "not modelled".to_owned(),
            |fake| fake.0.borrow().output("player.exe", Role::Console),
        );
        if self.shown.as_ref() != Some(&console) {
            self.scene.app().audio_mut().set_default_output(&console);
            self.shown = Some(console.clone());
            self.follow = Some(self.ms + 50);
        }
        for (what, to) in SENT_AT_QUIT.take() {
            if what == format!("level {HEADSET}") {
                self.writes.push((self.ms - self.from.min(self.ms), to));
            }
        }
        for (what, to) in SENT.take() {
            let kind = what.split(' ').next().unwrap_or_default();
            if ["level", "default", "app"].contains(&kind) {
                let id = what.rsplit(['.', ' ']).next().unwrap_or_default();
                let at = self.ms - self.from.min(self.ms);
                self.sent.push(format!("{kind} {id} {to:.2} at {at} ms"));
            }
            if what == format!("level {HEADSET}") {
                self.writes.push((self.ms - self.from.min(self.ms), to));
            }
        }
        let audio = self.scene.app().audio_mut();
        let left = audio.busy.get(SPEAKERS).copied().unwrap_or(0);
        if left > self.busy_left {
            self.tries.push(self.ms);
        }
        self.busy_left = left;
        let copy = audio.playing_params(HEADSET).map(|params| params.gain);
        let copy = copy.filter(|_| audio.playing_ids().iter().any(|id| id == HEADSET));
        let stored = &audio.local_volumes.stored;
        let found = stored.found.get(HEADSET).copied();
        let memory = [&stored.found, &stored.remembered, &stored.left]
            .map(|levels| levels.get(HEADSET).map(|level| format!("{level:.2}")));
        let session = audio.session.is_some();
        let waits = audio.next_start.is_some();
        let fades = audio.retiring.len();
        if session && self.started.is_none() && self.from > 0 {
            self.started = Some(self.ms - self.from);
        }
        if copy.is_some() && self.copied.is_none() && self.from > 0 {
            self.copied = Some((self.ms - self.from, found));
        }
        let heard = match (console == HEADSET, copy) {
            (true, Some(_)) => "the computer's own sound and AudioSync's copy",
            (true, None) => "the computer's own sound",
            (false, Some(_)) => "AudioSync's copy",
            (false, None) => "nothing",
        };
        if self
            .levels
            .last()
            .is_none_or(|(_, was, what)| *was != read || what != heard)
        {
            self.levels.push((self.ms, read, heard.to_owned()));
        }
        let now = format!(
            "output at {read:.2}, on it {heard}, default {console}, copy's gain {copy:?}, the app's \
             output {app:?}, session {session}, a start waits {waits}, fades {fades}, found, \
             remembered and left {memory:?}"
        );
        if now != self.seen && !played_before() {
            println!(
                "CLOCK {} {}: {} ms: {now}",
                env!("CARGO_PKG_VERSION"),
                self.name,
                self.ms as i64 - self.from as i64
            );
            self.seen = now;
        }
    }

    /// A poll's own three steps, a key's step between the last two.
    fn open_under_the_key(&mut self) {
        let audio = self.scene.app().audio_mut();
        if self.in_the_opening && self.key.is_some() && audio.next_start.is_some() {
            audio.reap(false);
            if audio.retiring.is_empty() {
                audio.put_back_local_volumes();
                self.note();
                let step = self.key.unwrap().1;
                self.press(step);
                println!(
                    "CLOCK {} {}: a key's step lands while the capture opens",
                    env!("CARGO_PKG_VERSION"),
                    self.name
                );
                self.note();
                self.scene.app().audio_mut().start_when_faded();
                self.note();
            }
        }
    }

    /// The look at the one app's output is as old as the clock says, in both versions.
    fn age_the_app_look(&mut self) {
        let audio = self.scene.app().audio_mut();
        if audio.app_checked != self.app_checked {
            self.app_looked = audio.app_checked.map(|_| self.ms);
            self.app_looks.extend(self.app_looked);
        }
        let age = self
            .app_looked
            .map(|at| Duration::from_millis(self.ms - at));
        self.app_checked = age.map(|age| Instant::now() - age);
        audio.app_checked = self.app_checked;
    }

    /// Sets that look's turn so that one falls `after` ms after `to`, and one every 3 s before it.
    fn app_looks_at(&mut self, to: u64, after: i64) {
        let left = (to as i64 - self.ms as i64 + after).rem_euclid(EVERY_LOOK as i64);
        self.app_looked = Some(self.ms + left as u64 - EVERY_LOOK);
        self.app_checked = Some(Instant::now());
        self.scene.app().audio_mut().app_checked = self.app_checked;
        self.age_the_app_look();
    }

    /// When the app looked at the one app's output from 3.5 s before `off` to 7 s after it.
    fn app_look_times(&self, off: u64) -> String {
        let near = |looks: &[u64]| -> Vec<i64> {
            let since = looks.iter().map(|at| *at as i64 - off as i64);
            since.filter(|ms| (-3500..=7000).contains(ms)).collect()
        };
        format!(
            "the app's output looked at {:?} ms, left due {:?} ms",
            near(&self.app_looks),
            near(&self.app_waits)
        )
    }

    fn look_now(&mut self) {
        self.scene.hold_clock();
        self.age_the_app_look();
        let due = self.app_looked.is_none_or(|at| self.ms - at >= EVERY_LOOK);
        self.scene
            .app()
            .audio_mut()
            .hold_ui_loop(Duration::from_millis(500));
        if self.look % EVERY_LOOK == 0 {
            self.scene.app().audio_mut().default_checked = None;
            self.checks.0 += 1;
            self.checked.push(self.ms);
        }
        self.open_under_the_key();
        let speaker = if self.speaker_is_on() { "a" } else { "no" };
        self.scene.app().poll();
        self.scene.hold_clock();
        self.tell_reads("the look");
        let said = format!(
            "{speaker} speaker on before it, {}, {}, {}",
            self.fades(),
            self.remembers(),
            self.holds()
        );
        self.looks.push((self.ms, said));
        self.age_the_app_look();
        if due && self.app_looked.is_none() {
            self.app_waits.push(self.ms);
        }
        if self.first_look.is_none() {
            let ran = self.fades();
            let at = self.ms - self.from.min(self.ms);
            self.first_look = Some(format!(
                "the first look at {at} ms with {ran}, {}",
                self.holds()
            ));
        }
        self.note();
    }

    fn speaker_is_on(&mut self) -> bool {
        let audio = self.scene.app().audio_mut();
        let listed = |id: &str| audio.present.iter().any(|one| one.id == id);
        audio.policy.enabled_ids().into_iter().any(listed) || !audio.enabled_airplay().is_empty()
    }

    /// Before an act: whether the app has read the default as it is now.
    fn at_act(&mut self, what: &str) {
        let console = self.console();
        let read =
            DEFAULTS_READ.with_borrow(|seen| seen.last().is_some_and(|one| one.1 == console));
        let said = if read { "read" } else { "not read" };
        self.at_acts.push((self.ms, format!("{what}: {said}")));
    }

    fn tell_reads(&mut self, by: &'static str) {
        let audio = self.scene.app().audio_mut();
        let read = audio.held_out().iter().any(|id| id == HEADSET);
        let network = !audio.enabled_airplay().is_empty();
        if self.reads.last().is_some_and(|last| last.1) != read {
            self.reads.push((self.ms, read, by));
        }
        if self.network.last().is_some_and(|last| last.1) != network {
            self.network.push((self.ms, network));
        }
    }

    /// Where the app would put the default and the one app back.
    fn remembers(&mut self) -> String {
        let audio = self.scene.app().audio_mut();
        let named = |set: Option<String>| {
            let set = set.unwrap_or("nothing".to_owned());
            let mut outputs = [SPEAKERS, HEADSET, DESK, CABLE].into_iter();
            let named = outputs.find(|id| set.contains(*id));
            let other = if set.is_empty() { "none" } else { "nothing" };
            named.map_or(other.to_owned(), short)
        };
        let default = audio.default_switch.record().map(|one| one.console.clone());
        let app = audio.app_redirect.record();
        let app = app.and_then(|record| Some(record.apps.first()?.console.clone()));
        format!("default from {}, app from {}", named(default), named(app))
    }

    /// Since when the app reads his move, the network speaker is on, and what the looks around the Off found.
    fn told_since(&self, off: u64) -> String {
        let since = |at: u64| at as i64 - off as i64;
        let near = |at: u64| (-11_000..=7000).contains(&since(at));
        let reads = self.reads.iter().filter(|one| near(one.0));
        let reads = reads.map(|(at, read, by)| {
            let what = if *read { "read" } else { "let go" };
            format!("{what} at {} ms by {by}", since(*at))
        });
        let network = self.network.iter().filter(|one| near(one.0));
        let network = network.map(|(at, on)| {
            let what = if *on { "on" } else { "off" };
            format!("{what} at {} ms", since(*at))
        });
        let looks = self
            .looks
            .iter()
            .filter(|one| (0..=3500).contains(&since(one.0)));
        let looks = looks.map(|(at, said)| format!("{} ms: {said}", since(*at)));
        format!(
            "his move [{}]; the den [{}]; looks [{}]; as he acts [{}]; the default read [{}]",
            reads.collect::<Vec<_>>().join(", "),
            network.collect::<Vec<_>>().join(", "),
            looks.collect::<Vec<_>>().join(" / "),
            told_after(&self.at_acts, off),
            DEFAULTS_READ.with_borrow(|seen| {
                let seen: Vec<_> = seen.iter().map(|(at, id)| (*at, short(id))).collect();
                told_after(&seen, off)
            })
        )
    }

    /// What the stream is and whether the app still remembers where the default and the app were.
    fn holds(&mut self) -> String {
        let audio = self.scene.app().audio_mut();
        let whole = audio.session.as_ref().is_some_and(|session| {
            matches!(&session.target, CaptureTarget::Loopback(activation)
                if activation.mode == LoopbackMode::ExcludeTree)
        });
        let app = audio.app_redirect.record();
        format!(
            "stream {}, default kept {}, app kept {}",
            match (audio.session.is_some(), whole) {
                (true, true) => "whole",
                (true, false) => "app",
                _ => "none",
            },
            audio.default_switch.engaged(),
            app.is_some_and(|record| !record.apps.is_empty()),
        )
    }

    /// `ms` pass, in steps of 10.
    fn pass(&mut self, ms: u64) {
        FADE_TIME.set(Some((self.name.clone(), self.fade)));
        for _ in 0..ms / 10 {
            self.scene.hold_clock();
            self.age_the_app_look();
            self.ms += 10;
            NOW.set(self.ms);
            let audio = self.scene.app().audio_mut();
            // Only the scene's clock brings the look at the default round.
            audio.default_checked = audio.default_checked.map(|_| Instant::now());
            // An ended fade is as old as the longest wait for one, so also his next step finds it ended.
            for entry in &mut audio.retiring {
                entry.since -= Duration::from_millis(10);
                let age = entry.since.elapsed().as_millis() as u64;
                if age < self.fade {
                    self.faded = self.ms;
                }
                if (self.fade..500).contains(&age) {
                    entry.since -= Duration::from_millis(500);
                }
            }
            audio.driver().hold_fades(true);
            if let Some((until, step)) = self.key {
                if self.ms > until {
                    self.key = None;
                } else if self.ms % 100 < 10 || self.ms % 100 / 10 == 3 || self.ms % 100 / 10 == 7 {
                    self.press(step);
                    self.tell();
                }
            }
            // HEAD ONLY
            if self.follow.is_some_and(|at| self.ms >= at) {
                self.follow = None;
                self.scene.hold_clock();
                Backend::follow_outputs(self.scene.app());
                self.scene.hold_clock();
                self.tell_reads("the notice");
            }
            // HEAD ONLY ENDS
            if self.ms >= self.look {
                self.look_now();
                self.look += 500;
            }
            self.tell_reads("an act");
            self.app_plays();
            self.note();
            let copied = self.scene.app().audio_mut().playing_ids();
            if self.console() == HEADSET && copied.iter().any(|id| id == HEADSET) {
                self.both += 10;
            }
        }
    }

    /// The speakers go, and the app's log tells from here on whether it saw that.
    fn speakers_drop(&mut self, drop: u32) -> (u64, usize) {
        let told = seen_gone();
        STEP.set(format!("drop {drop}"));
        self.scene.act(Act::UnplugQuietly(SPEAKERS));
        self.follow = Some(self.ms + 50);
        (self.ms, told)
    }

    fn speakers_return(&mut self, drop: u32, (gone, told): (u64, usize)) {
        let (heard, sounds) = Hears::now(self);
        let read = if seen_gone() > told {
            "read"
        } else {
            "not read"
        };
        if !played_before() {
            println!(
                "GONE {} {} | drop {drop} at {gone} ms, back at {} ms, by the app's own log {read} | {heard:.4} {sounds}",
                env!("CARGO_PKG_VERSION"),
                self.name,
                self.ms
            );
        }
        STEP.set(format!("return {drop}"));
        self.comes_back(SPEAKERS);
    }

    /// On to `ms` after a look.
    fn after_a_look(&mut self, ms: u64) {
        let to = self.look + ms;
        self.pass(to - self.ms);
    }

    fn change(&mut self, what: &str) {
        self.note();
        self.from = self.ms;
        self.started = None;
        self.copied = None;
        self.writes.clear();
        self.first_look = None;
        self.own_back = None;
        let kept = self.levels.pop();
        self.levels.clear();
        self.levels
            .extend(kept.map(|(_, level, heard)| (self.ms, level, heard)));
        STEP.set(what.replace(',', ""));
        if !played_before() {
            println!("CLOCK {} {}: {what}", env!("CARGO_PKG_VERSION"), self.name);
        }
        if PLAY.get().is_some() {
            let (version, name) = (env!("CARGO_PKG_VERSION"), &self.name);
            println!("REPLAY {version} {name} | {what} at {} ms", self.ms);
        }
    }

    /// The line `same_ends.py` prints beside the other version's.
    fn end(mut self) {
        self.note();
        let mut spans = Vec::new();
        for (at, (from, read, heard)) in self.levels.iter().enumerate() {
            let until = self.levels.get(at + 1).map_or(self.ms, |next| next.0);
            spans.push(format!("{read:.2} for {} ms ({heard})", until - from));
        }
        let now = level(self.scene.app(), HEADSET);
        let end = if (now - self.last).abs() < 0.002 {
            "his last level"
        } else if now > self.last {
            "LOUDER than his last level"
        } else {
            "below his last level"
        };
        let started = self
            .started
            .map_or("no".to_owned(), |ms| format!("{ms} ms"));
        let copied = self.copied.map_or("never".to_owned(), |(ms, found)| {
            format!("after {ms} ms with {found:.2?} noted as found")
        });
        if let Some(before) = self.before_stop {
            println!(
                "KEPT {} {} | {before:.2} {now:.2}",
                env!("CARGO_PKG_VERSION"),
                self.name
            );
        }
        println!(
            "BESIDE {} {} | started after {started}, its copy {copied}; {}; writes {:?}; ends at {now:.2}, he set {:.2}: {end}",
            env!("CARGO_PKG_VERSION"),
            self.name,
            spans.join(", "),
            self.writes,
            self.last
        );
        if let Some((log, dir)) = PLAY_LOG.take() {
            assert!(log.flush(Duration::from_secs(10)), "the log is written");
            let lines = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default();
            for line in lines.lines() {
                if PLAY.get().is_some() && !line.contains("levels:") && !line.contains("status:") {
                    println!(
                        "REPLAY {} {} | {line}",
                        env!("CARGO_PKG_VERSION"),
                        self.name
                    );
                }
            }
        }
        let [default, apps] = WRITES.take();
        if !played_before() {
            println!(
                "WRITES {} {} | default [{}] | app [{}]",
                env!("CARGO_PKG_VERSION"),
                self.name,
                default.join(", "),
                apps.join(", ")
            );
        }
        let dir = self.scene.path.parent().map(Path::to_owned);
        drop(self);
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Road {
    AppToSystem,
    SystemToApp,
    SenderWithApp,
    SenderWithSystem,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hand {
    Still,
    Once(f32),
    Held(f32),
}

fn restart_played(
    rows: &mut Rows,
    road: Road,
    hand: Hand,
    opening: bool,
    linux: bool,
    silent: bool,
    found: f32,
    his: f32,
    fade: u64,
) {
    let app = matches!(road, Road::AppToSystem | Road::SenderWithApp);
    let hands = match hand {
        Hand::Still => "no hand on the volume".to_owned(),
        Hand::Once(to) => format!("he sets {to} in the wait"),
        Hand::Held(step) if step < 0.0 => "volume down held across it".to_owned(),
        Hand::Held(_) => "volume up held across it".to_owned(),
    };
    let device = if silent {
        "a silent output"
    } else {
        "no silent output"
    };
    // The key moves the default; where that is the silent output, his own
    // knob on the speaker is walked too.
    let knobs: &[bool] = if matches!(hand, Hand::Held(_)) {
        &[false, true]
    } else {
        &[true]
    };
    for &knob in knobs {
        let by = match (hand, knob) {
            (Hand::Held(_), true) => ", the speaker's own buttons",
            (Hand::Held(_), false) => ", the system's volume keys",
            _ => "",
        };
        let lands = if opening {
            ", a step as the capture opens"
        } else {
            ""
        };
        let name = format!(
            "{road:?}, {device}, found {found} his {his}, {hands}{by}{lands}, fade {fade} stand-in"
        );
        rows.play(|| {
            let mut clock = Clock::new(&name, linux, found, silent, app);
            clock.pick_default();
            clock.pass(1000);
            clock.scene.take(Act::On(HEADSET));
            clock.scene.take(Act::Start);
            clock.pass(4000);
            clock.turn(his);
            clock.pass(5000);
            clock.fade = fade;
            clock.knob = knob;
            clock.in_the_opening = opening;
            clock.after_a_look(100);
            if let Hand::Held(step) = hand {
                clock.key = Some((clock.ms + 1000, step));
                clock.pass(200);
            }
            let sender = matches!(road, Road::SenderWithApp | Road::SenderWithSystem);
            if sender {
                // Armed last: a volume told before it would end its wait early.
                clock.pass(clock.look - clock.ms - 10);
                let link = clock.scene.sender.link();
                let mut started = Some(StartedSender::browsing(link, None));
                let audio = clock.scene.app().audio_mut();
                audio.set_airplay_starter(Box::new(move || started.take()));
                // Its sender stopped 10 s ago, so the next look starts another.
                audio.sender_restart.failed(SenderStart::Due, 1);
            }
            let (none, headset): (&[&str], &[&str]) = (&[], &[HEADSET]);
            clock.copy_is_on(if app || silent { headset } else { none });
            clock.change(&format!("{road:?}"));
            clock.scene.hold_clock();
            match road {
                Road::AppToSystem => clock.source("system"),
                Road::SystemToApp => clock.source(PLAYER_KEY),
                Road::SenderWithApp | Road::SenderWithSystem => clock.pass(10),
            }
            clock.scene.hold_clock();
            clock.a_start_waits();
            clock.note();
            if let Hand::Once(to) = hand {
                clock.pass(100);
                clock.turn(to);
            }
            clock.pass(8000);
            let to_app = matches!(road, Road::SystemToApp | Road::SenderWithApp);
            clock.copy_is_on(if to_app || silent { headset } else { none });
            if !matches!(hand, Hand::Held(_)) {
                clock.stops();
            }
            clock.end();
        });
    }
}

fn restarts_played(roads: [Road; 2]) {
    QUIET.set(true);
    let mut rows = Rows::default();
    for road in roads {
        for linux in [false, true] {
            for silent in [true, false] {
                for found in [0.9, 0.2] {
                    for hand in [
                        Hand::Still,
                        Hand::Once(0.3),
                        Hand::Once(0.7),
                        Hand::Held(-0.01),
                        Hand::Held(0.01),
                    ] {
                        restart_played(&mut rows, road, hand, false, linux, silent, found, 0.5, 20);
                    }
                    restart_played(
                        &mut rows,
                        road,
                        Hand::Still,
                        false,
                        linux,
                        silent,
                        found,
                        0.5,
                        200,
                    );
                }
            }
        }
    }
    rows.all_played();
}

#[test]
fn clock_he_changes_the_source() {
    restarts_played([Road::AppToSystem, Road::SystemToApp]);
}

#[test]
fn clock_the_sender_restarts() {
    restarts_played([Road::SenderWithApp, Road::SenderWithSystem]);
}

/// A speaker switched off and on while another plays, the output picked as the
/// default before.
#[test]
fn clock_off_and_on_again() {
    QUIET.set(true);
    for linux in [false, true] {
        for found in [0.9_f32, 0.2] {
            for (picked, playing) in [
                (500, true),
                (1000, true),
                (2000, true),
                (3000, true),
                (4000, true),
                (5000, true),
                (500, false),
                (5000, false),
            ] {
                for between in [false, true] {
                    // 0 is the Off with no On after it.
                    for gap in [0, 20, 50, 100, 300, 600, 1000, 4000] {
                        if gap == 0 && between {
                            continue;
                        }
                        // The pick's age at the Off decides, so the late Ons have ages around 0.9.4's own look.
                        if gap >= 1000 && (between || !playing || picked == 5000)
                            || gap < 1000 && picked == 4000
                        {
                            continue;
                        }
                        let when = if playing { "playing" } else { "stopped" };
                        let set = match (between, gap) {
                            (_, 0) => "Off, nothing more".to_owned(),
                            (true, _) => format!("Off, he sets 0.4, On {gap} ms after Off"),
                            (false, _) => format!("Off, On {gap} ms after Off"),
                        };
                        let name = format!(
                            "{set}, found {found} his 0.5, the default picked \
                             {picked} ms before while {when}, fade 20 stand-in"
                        );
                        let mut clock = Clock::new(&name, linux, found, true, false);
                        if !playing {
                            clock.pick_default();
                            clock.pass(picked);
                        }
                        clock.scene.take(Act::On(DESK));
                        clock.scene.take(Act::On(HEADSET));
                        clock.pass(4000);
                        clock.turn(0.5);
                        clock.pass(5000);
                        clock.after_a_look(100);
                        let seen = DEFAULTS_READ.with_borrow(Vec::len);
                        let pick = clock.ms;
                        if playing {
                            clock.pick_default();
                            let from = clock.ms;
                            let mut over = None;
                            for _ in 0..picked / 10 {
                                clock.pass(10);
                                let audio = clock.scene.app().audio_mut();
                                let there = audio.playing_ids().iter().any(|id| id == HEADSET);
                                if !there && over.is_none() {
                                    over = Some(clock.ms - from);
                                }
                            }
                            println!(
                                "CHANGED {} {} | {}",
                                env!("CARGO_PKG_VERSION"),
                                clock.name,
                                over.map_or("still there at the Off".to_owned(), |ms| {
                                    format!("{ms} ms after his pick")
                                })
                            );
                        }
                        if playing {
                            // The default picked there ends the headset's copy, one version sooner.
                            let on = clock.scene.app().audio_mut().playing_ids();
                            assert!(on.iter().any(|id| id == DESK), "{}: {on:?}", clock.name);
                        } else {
                            clock.copy_is_on(&[HEADSET, DESK]);
                        }
                        clock.change("Off");
                        clock.scene.take(Act::Off(HEADSET));
                        clock.note();
                        if between {
                            clock.pass(10);
                            clock.turn(0.4);
                            clock.pass(gap - 10);
                        } else {
                            clock.pass(gap);
                        }
                        if gap > 0 {
                            clock.scene.take(Act::On(HEADSET));
                            clock.note();
                        }
                        clock.pass(8000);
                        if playing {
                            let look = DEFAULTS_READ.with_borrow(|read| {
                                let first = read.get(seen).filter(|one| one.1 == HEADSET);
                                first.map(|one| one.0.saturating_sub(pick))
                            });
                            println!(
                                "LOOKED {} {} | {} after his pick, the Off {picked} ms after it, \
                                 the On {gap} ms after the Off",
                                env!("CARGO_PKG_VERSION"),
                                clock.name,
                                look.map_or("never".to_owned(), |ms| format!("{ms} ms"))
                            );
                        }
                        clock.end();
                    }
                }
            }
        }
    }
}

/// Nothing unusual: the default at 0 or at 0.2, one On, turned up while it
/// streams, then a Stop or an Off.
#[test]
fn clock_ordinary_session() {
    QUIET.set(true);
    for linux in [false, true] {
        for found in [0.0_f32, 0.2] {
            for fade in [20, 200, 500] {
                for off in [false, true] {
                    let ends = if off { "Off" } else { "Stop" };
                    let name = format!(
                        "an ordinary session, found {found:.2}, turned to 0.9 while it streams, \
                         {ends}, fade {fade}"
                    );
                    let mut clock = Clock::new(&name, linux, found, true, false);
                    clock.fade = fade;
                    clock.pick_default();
                    clock.pass(4000);
                    clock.after_a_look(100);
                    clock.nothing_streams();
                    clock.change("On");
                    clock.scene.take(Act::On(HEADSET));
                    clock.note();
                    clock.pass(5000);
                    clock.copy_is_on(&[HEADSET]);
                    clock.turn(0.9);
                    clock.pass(5000);
                    assert!((level(clock.scene.app(), HEADSET) - 0.9).abs() < 0.002);
                    clock
                        .scene
                        .take(if off { Act::Off(HEADSET) } else { Act::Stop });
                    clock.note();
                    clock.pass(8000);
                    clock.nothing_streams();
                    let (heard, what) = Hears::now(&mut clock);
                    println!(
                        "ORDINARY {} {} | {:.2}, heard {heard:.2} {what}",
                        env!("CARGO_PKG_VERSION"),
                        clock.name,
                        level(clock.scene.app(), HEADSET)
                    );
                    clock.end();
                }
            }
        }
    }
}

/// Switched on as the volume goes down, then a Stop, with 0.9.4's look at
/// three places after the switch.
#[test]
fn clock_turned_down_as_it_starts() {
    QUIET.set(true);
    for linux in [false, true] {
        for look in [100, 250, 450] {
            for (after, stop) in [(200, 350), (300, 350), (100, 5000), (200, 5000)] {
                turned_down(linux, true, look, Some(after), false, stop);
            }
            turned_down(linux, true, look, None, false, 5000);
            turned_down(linux, true, look, None, true, 5000);
        }
        turned_down(linux, false, 450, Some(100), false, 5000);
    }
}

/// `after` ms from the switch he sets 0.2; `None` holds volume down from
/// 300 ms before the switch until 600 ms after it.
fn turned_down(linux: bool, silent: bool, look: u64, after: Option<u64>, knob: bool, stop: u64) {
    let device = if silent {
        "a silent output"
    } else {
        "no silent output"
    };
    let turned = match after {
        Some(after) => format!("turned from 0.9 to 0.2 after {after} ms"),
        None if knob => "the speaker's own volume down held across it".to_owned(),
        None => "the system's volume down key held across it".to_owned(),
    };
    let name =
        format!("switched on, {device}, {turned}, a look {look} ms after On, Stop at {stop} ms");
    let mut clock = Clock::new(&name, linux, 0.9, silent, false);
    clock.pick_default();
    clock.pass(3000);
    clock.after_a_look(500 - look);
    if after.is_none() {
        clock.pass(200);
        clock.knob = knob;
        clock.key = Some((clock.ms + 900, -0.02));
        clock.pass(300);
    }
    clock.nothing_streams();
    clock.change("On");
    clock.scene.take(Act::On(HEADSET));
    clock.note();
    if let Some(after) = after {
        clock.pass(after);
        clock.turn(0.2);
    }
    clock.pass(clock.from + stop - clock.ms);
    if stop >= 1000 {
        clock.copy_is_on(if silent { &[HEADSET] } else { &[] });
    }
    clock.scene.take(Act::Stop);
    clock.note();
    clock.pass(3000);
    clock.end();
}

/// The desk plays already as the headset is switched on and turned down, and
/// 5 s later the stream stops or only the headset goes off.
#[test]
fn clock_turned_down_while_another_plays() {
    QUIET.set(true);
    for linux in [false, true] {
        for after in [100, 200] {
            for stop in [true, false] {
                let ends = if stop { "Stop" } else { "only it Off" };
                let name = format!(
                    "switched on while the desk plays, a silent output, turned from 0.9 to 0.2 \
                     after {after} ms, a look 250 ms after On, {ends} at 5000 ms"
                );
                let mut clock = Clock::new(&name, linux, 0.9, true, false);
                clock.pick_default();
                clock.pass(1000);
                clock.scene.take(Act::On(DESK));
                clock.pass(4000);
                clock.after_a_look(250);
                clock.copy_is_on(&[DESK]);
                clock.change("On");
                clock.scene.take(Act::On(HEADSET));
                clock.note();
                clock.pass(after);
                clock.turn(0.2);
                clock.pass(5000 - after);
                clock.copy_is_on(&[HEADSET, DESK]);
                clock
                    .scene
                    .take(if stop { Act::Stop } else { Act::Off(HEADSET) });
                clock.note();
                clock.pass(3000);
                if stop {
                    clock.nothing_streams();
                } else {
                    clock.copy_is_on(&[DESK]);
                }
                clock.end();
            }
        }
    }
}

/// The key held across the restart, with a step while the capture opens and
/// without one.
#[test]
fn clock_a_key_held_across_a_restart() {
    QUIET.set(true);
    let mut rows = Rows::default();
    for road in [
        Road::AppToSystem,
        Road::SystemToApp,
        Road::SenderWithApp,
        Road::SenderWithSystem,
    ] {
        for linux in [false, true] {
            for found in [0.9, 0.2] {
                for step in [-0.01, 0.01] {
                    for opening in [false, true] {
                        restart_played(
                            &mut rows,
                            road,
                            Hand::Held(step),
                            opening,
                            linux,
                            true,
                            found,
                            0.5,
                            20,
                        );
                    }
                }
            }
        }
    }
    rows.all_played();
}

/// He ends the stream, turns the output and starts again inside the fade, on
/// an output no copy starts on: the computer's own sound is there, or another
/// app keeps it.
#[test]
fn clock_turned_between_a_stop_and_a_start() {
    QUIET.set(true);
    for linux in [false, true] {
        for (found, his) in [(0.9_f32, 0.2_f32), (0.2, 0.8)] {
            for kept in [false, true] {
                for ended in ["a Stop", "a Stop and Off", "the last speaker off"] {
                    let there = if kept {
                        "another app keeps it"
                    } else {
                        "the computer's own sound there"
                    };
                    let name =
                        format!("a start waits after {ended}, {there}, found {found} his {his}");
                    let mut clock = Clock::new(&name, linux, found, kept, !kept);
                    clock.pick_default();
                    clock.pass(1000);
                    clock.scene.take(Act::On(HEADSET));
                    let network = ended == "the last speaker off";
                    if network {
                        clock.scene.take(Act::On("kitchen"));
                    }
                    clock.scene.take(Act::Start);
                    clock.pass(4000);
                    clock.turn(0.5);
                    clock.pass(5000);
                    clock.after_a_look(100);
                    clock.copy_is_on(&[HEADSET]);
                    clock.change(ended);
                    match ended {
                        "a Stop" => clock.scene.take(Act::Stop),
                        "a Stop and Off" => {
                            clock.scene.take(Act::Stop);
                            clock.scene.take(Act::Off(HEADSET));
                        }
                        _ => {
                            clock.scene.take(Act::Off(HEADSET));
                            clock.scene.take(Act::Off("kitchen"));
                        }
                    }
                    if kept {
                        let busy = Some(BackendError::DeviceBusy);
                        clock.scene.app().audio_mut().fail_output(HEADSET, busy);
                    } else {
                        clock.source("system");
                    }
                    clock.pass(10);
                    clock.turn(his);
                    clock.scene.hold_clock();
                    if ended == "a Stop" {
                        clock.scene.take(Act::Start);
                    } else {
                        clock.scene.take(Act::On(HEADSET));
                    }
                    clock.scene.hold_clock();
                    clock.a_start_waits();
                    clock.note();
                    clock.pass(3000);
                    clock.copy_is_on(&[]);
                    clock.stops();
                    clock.end();
                }
            }
        }
    }
}

/// One app plays, he turns its output, and stops.
#[test]
fn clock_turned_while_one_app_plays() {
    QUIET.set(true);
    for linux in [false, true] {
        for silent in [false, true] {
            for (found, his) in [(0.9_f32, 0.2_f32), (0.2, 0.9)] {
                let device = if silent { "a" } else { "no" };
                let name =
                    format!("one app plays, {device} silent output, found {found} his {his}");
                let mut clock = Clock::new(&name, linux, found, silent, true);
                clock.pick_default();
                clock.pass(1000);
                clock.scene.take(Act::On(HEADSET));
                clock.scene.take(Act::Start);
                clock.pass(4000);
                clock.copy_is_on(&[HEADSET]);
                clock.change("one app plays");
                clock.turn(his);
                clock.pass(5000);
                clock.copy_is_on(&[HEADSET]);
                clock.stops();
                clock.nothing_streams();
                clock.end();
            }
        }
    }
}

/// One second into the session left to the computer he turns the output and
/// ends it 5 s later; the next session turns to 0.4 and stops, and pays nothing.
#[test]
fn clock_turned_after_the_source_changed() {
    QUIET.set(true);
    for linux in [false, true] {
        for (found, later) in [(0.9_f32, 0.2_f32), (0.2, 0.9)] {
            for ending in ["a Stop", "Off", "a quit"] {
                let name = format!(
                    "turned a second after the source changed, then {ending}, found {found} his \
                     0.5 then {later}"
                );
                let mut clock = Clock::new(&name, linux, found, false, true);
                clock.pick_default();
                clock.pass(1000);
                clock.scene.take(Act::On(HEADSET));
                clock.scene.take(Act::Start);
                clock.pass(4000);
                clock.turn(0.5);
                clock.pass(5000);
                clock.after_a_look(100);
                clock.copy_is_on(&[HEADSET]);
                clock.change("AppToSystem");
                clock.scene.hold_clock();
                clock.source("system");
                clock.scene.hold_clock();
                clock.a_start_waits();
                clock.note();
                while clock.scene.app().audio_mut().session.is_none() {
                    assert!(clock.ms < clock.from + 1000, "{}: never starts", clock.name);
                    clock.pass(10);
                }
                let mut reads = vec![level(clock.scene.app(), HEADSET)];
                clock.pass(1000);
                clock.copy_is_on(&[]);
                clock.turn(later);
                clock.pass(5000);
                clock.copy_is_on(&[]);
                reads.push(level(clock.scene.app(), HEADSET));
                match ending {
                    "a Stop" => clock.scene.take(Act::Stop),
                    "Off" => clock.scene.take(Act::Off(HEADSET)),
                    _ => {
                        clock.scene.take(Act::Quit(false));
                        clock.shown = None;
                    }
                }
                clock.note();
                clock.pass(3000);
                clock.nothing_streams();
                reads.push(level(clock.scene.app(), HEADSET));
                clock.source("system");
                if ending == "Off" {
                    clock.scene.take(Act::On(HEADSET));
                }
                clock.scene.take(Act::Start);
                clock.pass(4000);
                clock.copy_is_on(&[]);
                reads.push(level(clock.scene.app(), HEADSET));
                clock.turn(0.4);
                clock.pass(4000);
                clock.scene.take(Act::Stop);
                clock.note();
                clock.pass(3000);
                clock.nothing_streams();
                reads.push(level(clock.scene.app(), HEADSET));
                println!(
                    "TURNED {} {} | {reads:.2?}",
                    env!("CARGO_PKG_VERSION"),
                    clock.name
                );
                clock.end();
            }
        }
        for ending in ["a Stop", "Off", "a quit"] {
            turned_with_no_source_change(linux, ending);
        }
    }
}

/// The same turn from 0.9 to 0.2 while it streams, the source left alone.
fn turned_with_no_source_change(linux: bool, ending: &str) {
    let name =
        format!("turned with no source change, then {ending}, found 0.9 his 0.2 while it streams");
    let mut clock = Clock::new(&name, linux, 0.9, false, true);
    clock.pick_default();
    clock.pass(1000);
    clock.scene.take(Act::On(HEADSET));
    clock.scene.take(Act::Start);
    clock.pass(4000);
    clock.after_a_look(100);
    clock.copy_is_on(&[HEADSET]);
    clock.change("no change of the source");
    clock.pass(1000);
    clock.turn(0.2);
    clock.pass(5000);
    clock.copy_is_on(&[HEADSET]);
    match ending {
        "a Stop" => clock.scene.take(Act::Stop),
        "Off" => clock.scene.take(Act::Off(HEADSET)),
        _ => {
            clock.scene.take(Act::Quit(false));
            clock.shown = None;
        }
    }
    clock.note();
    clock.pass(8000);
    clock.nothing_streams();
    clock.end();
}

/// After an output was left to the computer and a Stop: a direct start of the
/// whole system, and then of one app, read as they do in 0.9.4.
#[test]
fn clock_the_next_sessions_after_a_source_change() {
    QUIET.set(true);
    for linux in [false, true] {
        for found in [0.9_f32, 0.2] {
            let name = format!("the next sessions after a source change, found {found} his 0.5");
            let mut clock = Clock::new(&name, linux, found, false, true);
            clock.pick_default();
            clock.pass(1000);
            clock.scene.take(Act::On(HEADSET));
            clock.scene.take(Act::Start);
            clock.pass(4000);
            clock.turn(0.5);
            clock.pass(5000);
            clock.after_a_look(100);
            clock.copy_is_on(&[HEADSET]);
            clock.change("AppToSystem");
            clock.scene.hold_clock();
            clock.source("system");
            clock.scene.hold_clock();
            clock.a_start_waits();
            clock.pass(4000);
            clock.copy_is_on(&[]);
            clock.stops();
            let mut reads = vec![level(clock.scene.app(), HEADSET)];
            for source in ["system", PLAYER_KEY] {
                clock.source(source);
                clock.nothing_streams();
                clock.scene.take(Act::Start);
                clock.pass(4000);
                let app = source == PLAYER_KEY;
                clock.copy_is_on(if app { &[HEADSET] } else { &[] });
                reads.push(level(clock.scene.app(), HEADSET));
                clock.stops();
                reads.push(level(clock.scene.app(), HEADSET));
            }
            println!(
                "NEXT {} {} | {reads:.2?}",
                env!("CARGO_PKG_VERSION"),
                clock.name
            );
            clock.before_stop = None;
            clock.end();
        }
    }
}

/// How a stream ends and another starts, after he picked the default himself.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Again {
    StopOn,
    StopStart,
    /// He picks one app and then the whole system again.
    ThereAndBack,
    /// He picks one app, which quits.
    AppPickedQuits,
    /// One app has played all along, and quits.
    AppQuits,
    /// He picks an app that doesn't start, so the whole system plays again.
    SourceRefused,
    SenderRestarts,
    /// The capture is lost and comes back at another rate.
    AnotherRate,
    /// The same, its first try refused.
    AnotherRateRefused,
    /// The PC sleeps, and the capture comes back after the wake.
    Wake,
    WakeAnotherRate,
    /// The on-demand rule lets the den go and takes it back.
    OnDemand,
    /// A Stop, and the den appears, which connects by itself.
    StopThenAuto,
    /// The last speaker off, and the den appears, which connects by itself.
    OffThenAuto,
    /// The app quits, and connects the den at its next launch.
    QuitThenAuto,
}

impl Again {
    /// How long before the look that ends the stream its cause comes.
    fn lead(self) -> u64 {
        match self {
            Again::AnotherRate | Again::Wake | Again::WakeAnotherRate => 1000,
            Again::AnotherRateRefused => 2000,
            _ => 0,
        }
    }

    fn at_a_look(self) -> bool {
        self.lead() > 0 || matches!(self, Again::SenderRestarts | Again::AppQuits)
    }

    fn connects(self) -> bool {
        matches!(
            self,
            Again::StopThenAuto | Again::OffThenAuto | Again::QuitThenAuto
        )
    }
}

struct Pick {
    again: Again,
    linux: bool,
    network: &'static str,
    fade: u64,
    picked: u64,
    /// When the stream ends, after a look.
    phase: u64,
    gap: u64,
    /// He picks right after the regular look at the default, so the next is 3 s away.
    late: bool,
}

/// What is heard, by 100 ms from the end of the stream.
#[derive(Default)]
struct Hears {
    bins: Vec<(f32, String)>,
    captures: usize,
    /// Each output the computer moved to by itself, and when.
    moves: Vec<String>,
    /// Each output the copy is kept off, once it changes, and when.
    holds: Vec<String>,
    /// When a capture started.
    starts: Vec<u64>,
    /// What still fades after the first look, and how much of it is a stream's.
    first_look: Option<(usize, usize)>,
    /// How long the computer's own sound and the copy have been on the headset, in ms.
    both: u64,
    both_longest: u64,
    /// How long no output of the computer has sounded, in ms.
    silent: u64,
    silent_longest: u64,
    /// The computer's own sound past Master: each output it played on, for how long and how high it read.
    own: Vec<(String, u64, f32)>,
    own_last: u64,
}

impl Hears {
    fn own_sound(&self) -> String {
        let each = self.own.iter();
        let each = each.map(|(name, ms, read)| format!("{name} {ms} ms at {read:.2}"));
        let each = each.collect::<Vec<_>>().join(", ");
        format!("own [{each}] until {} ms", self.own_last)
    }

    fn now(clock: &mut Clock) -> (f32, String) {
        let console = clock.sounds_at();
        let playing = clock.scene.app().audio_mut().playing_ids();
        let mut sum = 0.0;
        let mut what = Vec::new();
        for id in [SPEAKERS, HEADSET, DESK] {
            let app = clock.scene.app();
            let copy = app.audio_mut().playing_params(id).map(|params| params.gain);
            let copy = copy.filter(|_| playing.iter().any(|one| one == id));
            let own = if console == id { 1.0 } else { 0.0 };
            let read = level(app, id);
            sum += read * (own + copy.unwrap_or(0.0));
            let name = id.rsplit('.').next().unwrap_or(id);
            if own > 0.0 {
                what.push(format!("own sound on {name}"));
            }
            if let Some(copy) = copy {
                what.push(format!("copy on {name} x {copy:.3}"));
            }
        }
        if what.is_empty() {
            what.push("nothing local".to_owned());
        }
        (sum, what.join(" and "))
    }

    fn pass(&mut self, clock: &mut Clock, ms: u64) {
        for _ in 0..ms / 10 {
            let look = clock.look;
            let default = clock.sounds_at();
            let held = clock.scene.app().audio_mut().held_out();
            clock.pass(10);
            let moved = clock.sounds_at();
            if moved != default {
                let name = moved.rsplit('.').next().unwrap_or(&moved);
                self.moves
                    .push(format!("{name} at {} ms", clock.ms - clock.from));
            }
            let holds = clock.scene.app().audio_mut().held_out();
            if holds != held {
                let id = holds.first().map_or("none", String::as_str);
                let name = id.rsplit('.').next().unwrap_or(id);
                self.holds
                    .push(format!("{name} at {} ms", clock.ms - clock.from));
            }
            if clock.look != look && self.first_look.is_none() {
                let fading = &clock.scene.app().audio_mut().retiring;
                let streams = fading.iter().filter(|entry| entry.session.is_some());
                self.first_look = Some((fading.len(), streams.count()));
            }
            let captures = clock
                .scene
                .app()
                .audio_mut()
                .driver()
                .captures_started()
                .len();
            if captures != self.captures {
                self.captures = captures;
                self.starts.push(clock.ms - clock.from);
            }
            if moved != CABLE {
                let read = level(clock.scene.app(), &moved);
                let name = moved.rsplit('.').next().unwrap_or(&moved);
                self.own_last = clock.ms - clock.from;
                match self.own.iter_mut().find(|one| one.0 == name) {
                    Some((_, ms, high)) => (*ms, *high) = (*ms + 10, high.max(read)),
                    None => self.own.push((name.to_owned(), 10, read)),
                }
            }
            let (sum, what) = Hears::now(clock);
            let both = what.matches("on headset").count() == 2;
            self.both = if both { self.both + 10 } else { 0 };
            self.both_longest = self.both_longest.max(self.both);
            self.silent = if sum <= 0.0 { self.silent + 10 } else { 0 };
            self.silent_longest = self.silent_longest.max(self.silent);
            let at = ((clock.ms - clock.from).saturating_sub(1) / 100) as usize;
            if at == self.bins.len() {
                self.bins.push((sum, what));
            } else {
                let bin = &mut self.bins[at];
                if sum >= bin.0 {
                    *bin = (sum, what);
                }
            }
        }
    }

    fn spans(&self) -> String {
        let mut spans: Vec<(usize, usize, &(f32, String))> = Vec::new();
        for (at, bin) in self.bins.iter().enumerate() {
            match spans.last_mut() {
                Some(last) if last.2 == bin => last.1 = at + 1,
                _ => spans.push((at, at + 1, bin)),
            }
        }
        let spans = spans.into_iter().map(|(from, to, (sum, what))| {
            format!("{}-{} ms {sum:.4} {what}", from * 100, to * 100)
        });
        spans.collect::<Vec<_>>().join("; ")
    }
}

fn picked_then(pick: Pick, unmet: &mut Vec<String>) {
    let Pick {
        again,
        linux,
        network,
        fade,
        picked,
        phase,
        gap,
        late,
    } = pick;
    let when = match picked {
        NEVER => "no pick".to_owned(),
        _ => format!("picked {picked} ms before"),
    };
    let name = format!(
        "{again:?}, network {network}, fade {fade}, {when}, next look {} ms after, gap {gap}{}",
        500 - phase,
        if late {
            ", the default just looked at"
        } else {
            ""
        }
    );
    let one_app = again == Again::AppQuits;
    let mut clock = Clock::new(&name, linux, 0.9, true, one_app);
    let version = env!("CARGO_PKG_VERSION");
    let name = clock.name.clone();
    let mut premise = |met: bool, what: &str| {
        if !met {
            println!("UNMET {version} {name}: {what}");
            unmet.push(format!("{name}: {what}"));
        }
    };
    let den = clock.scene.den.clone();
    if again.connects() {
        clock.scene.sender.gone(&den);
        clock.pass(1000);
        clock.scene.act(Act::Auto("den"));
    }
    clock.scene.act(Act::On(HEADSET));
    if network != "none" {
        clock.scene.act(Act::On(network));
    }
    if network == "den" {
        clock.pass(500);
        clock.scene.sender.state(&den, SpeakerState::Playing);
    }
    clock.pass(5000);
    clock.fade = fade;
    let audio = clock.scene.app().audio_mut();
    premise(audio.session.is_some(), "nothing streams before");
    premise(
        audio.playing_ids() == [HEADSET],
        "no copy on the headset before",
    );
    if one_app {
        premise(clock.console() == SPEAKERS, "the default moved for one app");
    } else {
        premise(
            clock.console() == CABLE,
            "the silent output isn't the default before",
        );
    }
    let lead = again.lead();
    let before = clock
        .scene
        .app()
        .audio_mut()
        .driver()
        .captures_started()
        .len();
    let first = lead.max(picked);
    while late && clock.look % 3000 != 0 {
        clock.pass(10);
    }
    clock.after_a_look((phase + 20_000 - first) % 500);
    if picked > lead {
        clock.pick_default();
        clock.pass(picked - lead);
    }
    if lead > 0 {
        if matches!(again, Again::Wake | Again::WakeAnotherRate) {
            let audio = clock.scene.app().audio_mut();
            audio.notify_power(PowerNotice::Suspend);
            clock.pass(500);
            let audio = clock.scene.app().audio_mut();
            audio.pass_wall_time(Duration::from_secs(3600));
            audio.notify_power(PowerNotice::Resume);
        }
        let audio = clock.scene.app().audio_mut();
        audio.fail_capture(BackendError::DeviceGone);
        if again == Again::AnotherRateRefused {
            audio.refuse_next_capture(BackendError::DeviceGone);
        }
        if again != Again::Wake {
            audio.set_capture_setup(crate::audio::capture::CAPTURE_ATTEMPTS[3]);
        }
    }
    if picked > lead {
        clock.pass(lead);
    } else if picked != NEVER {
        clock.pass(lead - picked);
        clock.pick_default();
        clock.pass(picked);
    }
    let there = if picked == NEVER { CABLE } else { HEADSET };
    premise(clock.console() == there, "another default at the end");
    if again == Again::SenderRestarts {
        let link = clock.scene.sender.link();
        let mut started = Some(StartedSender::browsing(link, None));
        let audio = clock.scene.app().audio_mut();
        audio.set_airplay_starter(Box::new(move || started.take()));
        audio.sender_restart.failed(SenderStart::Due, 1);
    }
    let on = on(clock.scene.app()).len();
    let (sum, what) = Hears::now(&mut clock);
    let copy = what.contains("copy");
    let checks = clock.checks.0 - clock.checks.1;
    let captures = clock
        .scene
        .app()
        .audio_mut()
        .driver()
        .captures_started()
        .len();
    clock.change(&format!("{again:?}"));
    premise(captures == before, "the stream ended sooner");
    let mut hears = Hears {
        captures,
        ..Hears::default()
    };
    match again {
        Again::StopOn => {
            clock.scene.act(Act::Stop);
            hears.pass(&mut clock, gap);
            clock.scene.act(Act::On(HEADSET));
        }
        Again::StopStart => {
            clock.scene.act(Act::Stop);
            hears.pass(&mut clock, gap);
            clock.scene.act(Act::Start);
        }
        Again::ThereAndBack => {
            clock.source(PLAYER_KEY);
            hears.pass(&mut clock, gap);
            clock.source("system");
        }
        Again::AppPickedQuits => {
            clock.source(PLAYER_KEY);
            hears.pass(&mut clock, gap);
            clock.scene.app().audio_mut().quit_app(PLAYER);
        }
        Again::AppQuits => clock.scene.app().audio_mut().quit_app(PLAYER),
        Again::SourceRefused => {
            let audio = clock.scene.app().audio_mut();
            audio.refuse_next_capture(BackendError::DeviceGone);
            clock.source(PLAYER_KEY);
        }
        Again::OnDemand => {
            let id = id_of(&den);
            let audio = clock.scene.app().audio_mut();
            audio.apply_on_demand(vec![Action::Release(id.clone())]);
            hears.pass(&mut clock, gap);
            let audio = clock.scene.app().audio_mut();
            audio.apply_on_demand(vec![Action::Start(id)]);
        }
        Again::StopThenAuto | Again::OffThenAuto => {
            clock.scene.act(if again == Again::StopThenAuto {
                Act::Stop
            } else {
                Act::Off(HEADSET)
            });
            let audio = clock.scene.app().audio_mut();
            premise(audio.session.is_none(), "the stream doesn't end");
            hears.pass(&mut clock, gap);
            clock.scene.sender.appear(&den);
            hears.pass(&mut clock, 1000);
            clock.scene.sender.state(&den, SpeakerState::Playing);
        }
        Again::QuitThenAuto => {
            clock.scene.act(Act::Quit(false));
            clock.shown = None;
            hears.pass(&mut clock, 1000);
            clock.scene.sender.state(&den, SpeakerState::Playing);
        }
        _ => {}
    }
    hears.pass(&mut clock, 10_000);
    let audio = clock.scene.app().audio_mut();
    let streams = audio.session.is_some();
    let whole = audio.running_source() == Some(crate::audio::backend::SourceId::WholeSystem);
    let started = audio.driver().captures_started().len();
    if again == Again::StopThenAuto {
        premise(!streams, "it connects by itself after his Stop");
    } else {
        premise(streams, "nothing streams in the end");
        premise(whole, "the whole system isn't the source in the end");
    }
    match again {
        Again::OnDemand => premise(started == captures, "the stream started again"),
        Again::StopThenAuto | Again::QuitThenAuto => {}
        Again::AnotherRate | Again::AnotherRateRefused | Again::WakeAnotherRate => {
            premise(started > captures + 1, "no stream starts again");
        }
        Again::Wake => premise(started == captures + 1, "the capture didn't come back once"),
        _ => premise(started > captures, "no capture starts again"),
    }
    let end = clock.console();
    let (heard, _) = Hears::now(&mut clock);
    let (fades, streams) = hears.first_look.unwrap_or_default();
    println!(
        "WINDOW {version} {name} | at the end of the stream {sum:.4} {what}, copy {copy}, {on} on, \
         the default looked at {checks} times since his pick, fades at the first look {fades}, {streams} of them a stream's, both for {} ms, \
         both for {} ms in all since his pick, nothing heard for {} ms, captures start at {:?} ms | \
         {} | ends on {} at {heard:.4}",
        hears.both_longest,
        clock.both,
        hears.silent_longest,
        hears.starts,
        hears.spans(),
        end.rsplit('.').next().unwrap_or(&end),
    );
    let dir = clock.scene.path.parent().map(Path::to_owned);
    drop(clock);
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// He picks the speaker as the default while it plays, and a stream ends and
/// another starts.
fn picks_then(roads: &[Again], gaps: &[u64], networks: &[&'static str]) {
    QUIET.set(true);
    let mut unmet = Vec::new();
    for &again in roads {
        for linux in [false, true] {
            for &network in networks {
                for fade in [20, 200, 500] {
                    let source = matches!(again, Again::ThereAndBack | Again::AppPickedQuits);
                    let picks: &[u64] = if source {
                        &[
                            NEVER, 50, 300, 400, 500, 1000, 2000, 3000, 3500, 5000, 10_000,
                        ]
                    } else {
                        &[50, 300, 500, 1000, 3500, 5000, 10_000]
                    };
                    let lates: &[bool] = if source { &[false, true] } else { &[false] };
                    for (&picked, &late) in picks
                        .iter()
                        .flat_map(|one| lates.iter().map(move |late| (one, late)))
                    {
                        let phases: &[u64] = if again.at_a_look() {
                            &[490]
                        } else {
                            &[100, 400]
                        };
                        for &phase in phases {
                            for &gap in gaps {
                                let pick = Pick {
                                    again,
                                    linux,
                                    network,
                                    fade,
                                    picked,
                                    phase,
                                    gap,
                                    late,
                                };
                                picked_then(pick, &mut unmet);
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(
        unmet.is_empty(),
        "{} premises unmet: {unmet:#?}",
        unmet.len()
    );
}

/// No default picked at all.
const NEVER: u64 = 0;
const GAPS: [u64; 6] = [0, 20, 50, 100, 300, 500];
const NETWORKS: [&str; 3] = ["none", "kitchen", "den"];

#[test]
fn clock_window_stop_on() {
    picks_then(&[Again::StopOn], &GAPS, &NETWORKS);
}

#[test]
fn clock_window_stop_start() {
    picks_then(&[Again::StopStart], &GAPS, &NETWORKS);
}

#[test]
fn clock_window_source_there_and_back() {
    picks_then(&[Again::ThereAndBack], &GAPS, &NETWORKS);
}

#[test]
fn clock_window_source_picked_quits() {
    picks_then(&[Again::AppPickedQuits], &GAPS, &NETWORKS);
}

#[test]
fn clock_window_by_itself() {
    let roads = [
        Again::AppQuits,
        Again::SourceRefused,
        Again::SenderRestarts,
        Again::AnotherRate,
        Again::AnotherRateRefused,
        Again::Wake,
        Again::WakeAnotherRate,
    ];
    picks_then(&roads, &[0], &NETWORKS);
}

/// He switches the only speaker off, sets it lower once its fade has ended and
/// switches it on again, before or after 0.9.4 looks.
#[test]
fn clock_set_between_an_off_and_an_on() {
    for linux in [false, true] {
        for fade in [20, 200, 500] {
            for phase in [100, 460] {
                for road in [
                    "nothing between",
                    "picked as the default",
                    "plugged in again and picked",
                    "another speaker plays on",
                ] {
                    for gap in [Some(100), Some(300), Some(600), Some(1000), None] {
                        set_between(linux, fade, phase, road, gap);
                    }
                }
            }
        }
    }
}

fn set_between(linux: bool, fade: u64, phase: u64, road: &str, gap: Option<u64>) {
    let again = gap.map_or("no On after it".to_owned(), |gap| {
        format!("On {gap} ms after the fade")
    });
    let name = format!(
        "Off at 0.76, he sets 0.2, {road}, {again}, fade {fade}, Off {phase} ms after a look"
    );
    let mut clock = Clock::new(&name, linux, 0.76, true, false);
    clock.fade = fade;
    clock.pass(4000);
    clock.scene.take(Act::On(HEADSET));
    let beside = road == "another speaker plays on";
    if beside {
        clock.scene.take(Act::On(DESK));
    }
    clock.pass(4000);
    clock.after_a_look(phase);
    clock.copy_is_on(if beside { &[HEADSET, DESK] } else { &[HEADSET] });
    clock.change("Off");
    clock.scene.act(Act::Off(HEADSET));
    clock.note();
    let mut hears = Hears::default();
    hears.pass(&mut clock, fade);
    let look = clock.look;
    let audio = clock.scene.app().audio_mut();
    if road == "plugged in again and picked" {
        audio.disconnect_output(HEADSET);
        audio.connect_output_as(HEADSET, HEADSET, OutputKind::BuiltIn);
        audio.set_output_level(HEADSET, 0.76);
        clock.follow = Some(clock.ms + 50);
    }
    if road.contains("picked") {
        clock.pick_default();
    }
    hears.pass(&mut clock, 40);
    clock.turn(0.2);
    let mut looked = false;
    if let Some(gap) = gap {
        hears.pass(&mut clock, gap - 40);
        looked = clock.look != look;
        clock.scene.act(Act::On(HEADSET));
        clock.note();
    }
    let mut first = None;
    until_its_copy(&mut clock, &mut hears, 8000, &mut first);
    tell_set(clock, &hears, looked, first);
}

/// `ms` pass; the first time a copy is on the headset, and its level then.
fn until_its_copy(clock: &mut Clock, hears: &mut Hears, ms: u64, first: &mut Option<(u64, f32)>) {
    for left in (0..=ms / 10).rev() {
        let playing = clock.scene.app().audio_mut().playing_ids();
        if first.is_none() && playing.iter().any(|id| id == HEADSET) {
            *first = Some((clock.ms - clock.from, level(clock.scene.app(), HEADSET)));
        }
        if left > 0 {
            hears.pass(clock, 10);
        }
    }
}

fn tell_set(mut clock: Clock, hears: &Hears, looked: bool, first: Option<(u64, f32)>) {
    let (heard, what) = Hears::now(&mut clock);
    println!(
        "SETOFF {} {} | looked {looked} | first {} | end {:.2} {heard:.4} {what} | his {:.2} | {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        first.map_or("never".to_owned(), |(ms, level)| format!(
            "{level:.2} at {ms} ms"
        )),
        level(clock.scene.app(), HEADSET),
        clock.last,
        hears.spans()
    );
    clock.end();
}

/// While it streams he presses the volume key once or moves the system's own
/// slider, of the default output or of the speaker itself.
#[test]
fn clock_heard_as_he_moves_the_volume() {
    for linux in [false, true] {
        for app in [false, true] {
            for speaker in [false, true] {
                for slides in [false, true] {
                    for up in [false, true] {
                        for phase in [100, 460] {
                            heard_as_he_moves(linux, app, speaker, slides, up, phase);
                        }
                    }
                }
            }
        }
    }
}

fn heard_as_he_moves(linux: bool, app: bool, speaker: bool, slides: bool, up: bool, phase: u64) {
    let name = format!(
        "{} streams, {} {} on {}, {phase} ms after a look",
        if app { "one app" } else { "the whole system" },
        if slides { "the slider" } else { "the key" },
        if up { "up" } else { "down" },
        if speaker {
            "the speaker"
        } else {
            "the default"
        }
    );
    let mut clock = Clock::new(&name, linux, 0.5, true, app);
    clock.pass(4000);
    clock.scene.take(Act::On(HEADSET));
    clock.scene.take(Act::Start);
    clock.pass(4000);
    clock.copy_is_on(&[HEADSET]);
    clock.after_a_look(phase);
    let id = if speaker {
        HEADSET.to_owned()
    } else {
        clock.console()
    };
    let was = level(clock.scene.app(), &id);
    let by = match (slides, up) {
        (false, false) => -0.0625,
        (false, true) => 0.0625,
        (true, false) => -0.3,
        (true, true) => 0.3,
    };
    let to = (was + by).clamp(0.0, 1.0);
    let mut heard = Hears::now(&mut clock);
    let mut shown = shows(&mut clock, &id);
    let before = format!("{:.4} {}", heard.0, heard.1);
    let (mut sounds, mut window) = (Vec::new(), Vec::new());
    clock.scene.app().audio_mut().set_output_level(&id, to);
    clock.tell();
    for ms in (0..=3000).step_by(10) {
        if ms > 0 {
            clock.pass(10);
        }
        let now = Hears::now(&mut clock);
        if now != heard {
            sounds.push(format!("{ms} ms {:.4} {}", now.0, now.1));
            heard = now;
        }
        let now = shows(&mut clock, &id);
        if now != shown {
            window.push(format!("{ms} ms {now}"));
            shown = now;
        }
    }
    let end = level(clock.scene.app(), &id);
    println!(
        "ACT {} {} | {} {was:.4} to {to:.4}, ends {end:.4} | from {before}: {} | the window: {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        id.rsplit('.').next().unwrap_or(&id),
        sounds.join("; "),
        window.join("; ")
    );
    clock.end();
}

/// The window's Master and System slider of `id`.
fn shows(clock: &mut Clock, id: &str) -> String {
    let shown = clock.scene.app().snapshot();
    let system = shown
        .speaker(&format!("lc:{id}"))
        .and_then(|speaker| speaker.system_volume.clone());
    format!("Master {:.2}, {system:?}", shown.master_volume)
}

/// How the speaker goes and comes back where the app does one of the two.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Left {
    /// He switches it off; plugged in again, it connects by itself.
    OffThenAuto,
    /// Its plug drops out and it comes back while it is on.
    PlugDrops,
    /// Another app takes it for a while.
    HeldAWhile,
    AppToSystem,
    SystemToApp,
    /// The app switches it off as it doesn't start, and he switches it on.
    RefusedThenOn,
    /// The same, and it connects by itself once plugged in again.
    RefusedThenAuto,
    /// Unplugged, he switches it off, and on once it is back.
    UnpluggedThenOn,
    /// The new source and the old one don't start, and he starts it again.
    SourceRefusedThenStart,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Turn {
    OnePress,
    HeldKey,
    Slider,
}

impl Clock {
    /// The headset is back at the level it left with, and the system tells of it.
    fn plug_in(&mut self) {
        let at = self.scene.gone.iter().position(|one| one.id == HEADSET);
        let back = self.scene.gone.remove(at.expect("unplugged"));
        self.scene.fake.0.borrow_mut().endpoints.push(back);
        self.scene.here.push(HEADSET);
        let left = self.scene.levels[1].1;
        let audio = self.scene.app().audio_mut();
        audio.connect_output_as(HEADSET, HEADSET, OutputKind::BuiltIn);
        audio.set_output_level(HEADSET, left);
        self.follow = Some(self.ms + 50);
    }

    fn unplug(&mut self) {
        self.scene.act(Act::UnplugQuietly(HEADSET));
        self.follow = Some(self.ms + 50);
    }

    fn hand(&mut self, turn: Turn) {
        self.knob = true;
        match turn {
            Turn::OnePress => {
                self.press(-0.0625);
                self.tell();
            }
            Turn::HeldKey => self.key = Some((self.ms + 200, -0.02)),
            Turn::Slider => self.turn(0.2),
        }
    }
}

/// The app itself switches the speaker off or on, and he moves its volume
/// once between the two.
#[test]
fn clock_set_as_the_app_switches() {
    let mut rows = Rows::default();
    for linux in [false, true] {
        for fade in [20, 200, 500] {
            for left in [
                Left::OffThenAuto,
                Left::PlugDrops,
                Left::HeldAWhile,
                Left::AppToSystem,
                Left::SystemToApp,
                Left::RefusedThenOn,
                Left::RefusedThenAuto,
                Left::UnpluggedThenOn,
                Left::SourceRefusedThenStart,
            ] {
                for turn in [Turn::OnePress, Turn::HeldKey, Turn::Slider] {
                    for gap in [300, 700] {
                        rows.play(|| app_switches(linux, fade, left, turn, gap));
                    }
                }
            }
        }
    }
    rows.all_played();
}

fn app_switches(linux: bool, fade: u64, left: Left, turn: Turn, gap: u64) {
    let name = format!("{left:?} at 0.76, {turn:?}, gap {gap}, fade {fade}");
    let one_app = left == Left::AppToSystem;
    let mut clock = Clock::new(&name, linux, 0.76, true, one_app);
    clock.fade = fade;
    let auto = matches!(left, Left::OffThenAuto | Left::RefusedThenAuto);
    if auto {
        Backend::set_auto_connect(clock.scene.app(), &format!("lc:{HEADSET}"), true);
    }
    clock.pass(4000);
    clock.scene.take(Act::On(HEADSET));
    clock.scene.take(Act::Start);
    clock.pass(4000);
    clock.after_a_look(100);
    clock.copy_is_on(&[HEADSET]);
    clock.change(&format!("{left:?}"));
    let mut hears = Hears::default();
    let mut first = None;
    match left {
        Left::OffThenAuto => {
            clock.scene.act(Act::Off(HEADSET));
            clock.note();
            hears.pass(&mut clock, fade);
            clock.unplug();
            hears.pass(&mut clock, 20);
            clock.plug_in();
        }
        Left::PlugDrops => {
            clock.unplug();
            hears.pass(&mut clock, 2000);
            clock.plug_in();
        }
        Left::HeldAWhile => {
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(HEADSET, Some(BackendError::DeviceBusy));
            audio.end_renderer(HEADSET);
            hears.pass(&mut clock, 1000);
        }
        Left::AppToSystem => clock.source("system"),
        Left::SystemToApp => clock.source(PLAYER_KEY),
        Left::RefusedThenOn | Left::RefusedThenAuto => {
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(HEADSET, Some(BackendError::UnsupportedFormat));
            audio.end_renderer(HEADSET);
            // Until the look that switches it off.
            hears.pass(&mut clock, 410);
            clock.scene.app().audio_mut().fail_output(HEADSET, None);
            if left == Left::RefusedThenAuto {
                clock.unplug();
                hears.pass(&mut clock, 20);
                clock.plug_in();
            }
        }
        Left::UnpluggedThenOn => {
            clock.unplug();
            hears.pass(&mut clock, 1000);
            clock.scene.act(Act::Off(HEADSET));
            hears.pass(&mut clock, fade);
            clock.plug_in();
        }
        Left::SourceRefusedThenStart => {
            let audio = clock.scene.app().audio_mut();
            audio.refuse_captures(Some(BackendError::DeviceGone));
            clock.source(PLAYER_KEY);
            hears.pass(&mut clock, fade);
        }
    }
    let look = clock.look;
    let audio = clock.scene.app().audio_mut();
    let (streams, fades) = (audio.session.is_some(), audio.retiring.len());
    let still = audio.playing_ids().iter().any(|id| id == HEADSET);
    let (is_on, owed) = (on(clock.scene.app()).len(), {
        let stored = &clock.scene.app().audio_mut().local_volumes.stored;
        stored.found.contains_key(HEADSET)
    });
    println!(
        "GAP {} {} | {} ms after the change: streams {streams}, {fades} fades, the copy still \
         there {still}, {is_on} on, the level before it owed {owed}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        clock.ms - clock.from
    );
    hears.pass(&mut clock, 20);
    clock.hand(turn);
    until_its_copy(&mut clock, &mut hears, gap - 20, &mut first);
    let looked = clock.look != look;
    match left {
        Left::HeldAWhile => {
            clock.scene.app().audio_mut().fail_output(HEADSET, None);
        }
        Left::RefusedThenOn | Left::UnpluggedThenOn => {
            clock.scene.act(Act::On(HEADSET));
        }
        Left::SourceRefusedThenStart => {
            clock.scene.app().audio_mut().refuse_captures(None);
            clock.scene.act(Act::Start);
        }
        _ => {}
    }
    clock.note();
    until_its_copy(&mut clock, &mut hears, 12_000, &mut first);
    tell_set(clock, &hears, looked, first);
}

#[test]
fn clock_window_on_demand() {
    picks_then(&[Again::OnDemand], &[0, 500], &["den"]);
}

#[test]
fn clock_window_auto_connect() {
    let roads = [Again::StopThenAuto, Again::OffThenAuto];
    picks_then(&roads, &GAPS, &["none"]);
    picks_then(&[Again::QuitThenAuto], &[0], &["none", "kitchen"]);
}

/// A scene told step by step: the default, what is heard and each version's record.
struct Story {
    clock: Clock,
    kind: String,
    at: usize,
    /// His level, heard while the speaker played last.
    his: f32,
}

impl Story {
    fn new(kind: &str, linux: bool, picked: bool, master: f64, row: f64, level: f32) -> Story {
        Story::after_a_pick(None, kind, linux, picked, master, row, level)
    }

    /// The same where he picks `pick` as the computer's default before the speakers go on.
    fn after_a_pick(
        pick: Option<&'static str>,
        kind: &str,
        linux: bool,
        picked: bool,
        master: f64,
        row: f64,
        level: f32,
    ) -> Story {
        QUIET.set(true);
        let mut clock = Clock::new(kind, linux, 0.6, true, false);
        clock.scene.act(Act::Told(SPEAKERS, level));
        clock.scene.act(Act::Row(SPEAKERS, row));
        clock.scene.act(Act::Master(master));
        clock.pass(1000);
        assert_eq!(
            clock.console(),
            SPEAKERS,
            "{kind}: the computer plays elsewhere"
        );
        clock.scene.configured.store(picked, Ordering::Relaxed);
        if let Some(id) = pick {
            clock.default_to(id, "he picks it");
            clock.pass(1000);
            assert_eq!(clock.console(), id, "{kind}: his pick stands");
        }
        let mut told = Story {
            clock,
            kind: kind.to_owned(),
            at: 0,
            his: 0.0,
        };
        told.act(Act::On(SPEAKERS), 5000);
        told.clock.copy_is_on(&[SPEAKERS]);
        assert_eq!(told.clock.console(), CABLE, "{kind}: the default stays");
        told
    }

    /// One thing he does, and `ms` after it.
    fn step(&mut self, what: &str, does: impl FnOnce(&mut Clock), ms: u64) {
        self.at += 1;
        CHOSEN.take();
        self.clock.change(what);
        self.clock.sent.clear();
        does(&mut self.clock);
        self.clock.note();
        let mut hears = Hears::default();
        let default = self.clock.console();
        let held = self.clock.scene.app().audio_mut().held_out();
        let look = self.clock.look - self.clock.ms;
        hears.pass(&mut self.clock, ms);
        let (heard, sounds) = Hears::now(&mut self.clock);
        let audio = self.clock.scene.app().audio_mut();
        let streams = audio.session.is_some();
        let (engaged, switched) = (
            audio.default_switch.engaged(),
            audio.default_switch.switched(),
        );
        if audio.playing_ids().iter().any(|id| id == SPEAKERS) {
            self.his = heard;
        }
        let short = |id: &str| id.rsplit('.').next().unwrap_or(id).to_owned();
        println!(
            "TOLD {} {} | {} {what} | default {} then {}, streams {streams}, engaged {engaged}, \
             switched {switched}, held out at the act {}, the default moved by [{}], went [{}], held out then [{}], next look {look} ms after | {} | ends at {heard:.4} {sounds}, his {:.4}",
            env!("CARGO_PKG_VERSION"),
            self.clock.name,
            self.at,
            short(&default),
            short(&self.clock.console()),
            held.first().map_or("none".to_owned(), |id| short(id)),
            CHOSEN.take().join(" then "),
            hears.moves.join(", "),
            hears.holds.join(", "),
            hears.spans(),
            self.his,
        );
        let read: Vec<String> = [SPEAKERS, HEADSET, DESK]
            .into_iter()
            .map(|id| format!("{} {:.4}", short(id), level(self.clock.scene.app(), id)))
            .collect();
        println!(
            "STANDS {} {} | {} | {}",
            env!("CARGO_PKG_VERSION"),
            self.clock.name,
            self.at,
            read.join(", ")
        );
        let notices = self.clock.scene.app().snapshot().notices;
        println!(
            "WROTE {} {} | {} | {:?}, {} notices of a speaker that couldn't start",
            env!("CARGO_PKG_VERSION"),
            self.clock.name,
            self.at,
            self.clock.sent,
            notices
                .iter()
                .filter(|one| format!("{:?}", one.message).starts_with("SpeakerFailed"))
                .count()
        );
        let audio = self.clock.scene.app().audio_mut();
        let mut on = audio.enabled_outputs();
        on.extend(audio.enabled_airplay());
        on.extend(audio.cast_enabled());
        let on: Vec<String> = on.iter().map(|id| short(id)).collect();
        println!(
            "ON {} {} | {} | {on:?}",
            env!("CARGO_PKG_VERSION"),
            self.clock.name,
            self.at
        );
        let clock = &self.clock;
        let checked = clock.checked.iter().filter(|at| **at > clock.from);
        let checked: Vec<u64> = checked.map(|at| at - clock.from).collect();
        println!(
            "CHECKED {} {} | {} | {checked:?}",
            env!("CARGO_PKG_VERSION"),
            clock.name,
            self.at
        );
    }

    fn act(&mut self, act: Act, ms: u64) {
        let name = format!("{act:?}").replace("{0.0.0.00000000}.", "");
        self.step(&name, |clock| clock.scene.act(act), ms);
    }

    /// The headset switched on, and when its copy first plays there.
    fn sounds(&mut self, which: &str, ms: u64) {
        self.step(which, |clock| clock.scene.act(Act::On(HEADSET)), ms);
        let after = self.clock.copied.map(|(at, _)| at);
        println!(
            "SOUNDS {} {} | {which}: {}",
            env!("CARGO_PKG_VERSION"),
            self.clock.name,
            after.map_or("never".to_owned(), |at| format!("after {at} ms"))
        );
    }

    /// The system tells of an output that left, also where it wasn't the default.
    fn unplug(&mut self, id: &'static str, ms: u64) {
        let name = id.rsplit('.').next().unwrap_or(id);
        self.step(
            &format!("he unplugs the {name}"),
            |clock| {
                clock.scene.act(Act::UnplugQuietly(id));
                clock.follow = Some(clock.ms + 50);
            },
            ms,
        );
    }

    fn end(self) {
        let dir = self.clock.scene.path.parent().map(Path::to_owned);
        println!(
            "TOLD {} {} has {} steps",
            env!("CARGO_PKG_VERSION"),
            self.kind,
            self.at
        );
        drop(self.clock);
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// He picks a USB output as the computer's while the speakers play, and unplugs it.
#[test]
fn clock_told_he_picks_a_usb_output_and_unplugs_it() {
    for (master, level) in [(18.0, 0.9), (80.0, 0.5)] {
        for linux in [false, true] {
            for wait in [200, 1000, 5000] {
                for phase in [100, 400] {
                    for fade in [20, 200, 500] {
                        let kind = format!(
                            "picks a USB output for {wait} ms, Master {master}, fade {fade}, \
                             next look {} ms after",
                            500 - phase
                        );
                        let mut told = Story::new(&kind, linux, false, master, 60.0, level);
                        told.clock.fade = fade;
                        told.clock.after_a_look(phase);
                        told.step(
                            "he picks the desk",
                            |clock| {
                                clock.scene.configured.store(true, Ordering::Relaxed);
                                all_on(&clock.scene.fake, DESK);
                            },
                            wait,
                        );
                        told.unplug(DESK, 10_000);
                        assert_ne!(told.clock.console(), DESK, "{kind}: still there");
                        told.end();
                    }
                }
            }
        }
    }
}

/// Order 249: the headset switched on three times, the second time stopped at once or not,
/// the third while the last stream still counts as fading in one version.
#[test]
fn clock_told_three_ons_of_the_headset() {
    for linux in [false, true] {
        for stopped in [true, false] {
            for fade in [20, 200, 500] {
                for phase in [100, 400] {
                    for gap in [0, 60, 300, 1000] {
                        three_ons(linux, stopped, fade, phase, gap, false);
                        if gap > fade {
                            three_ons(linux, stopped, fade, phase, gap, true);
                        }
                    }
                }
            }
        }
    }
}

fn three_ons(linux: bool, stopped: bool, fade: u64, phase: u64, gap: u64, reported: bool) {
    QUIET.set(true);
    let kind = format!(
        "the headset on three times, the second {}, the third {gap} ms after its Stop{}, fade \
         {fade}, next look {} ms after the first",
        if stopped {
            "stopped at once"
        } else {
            "for 3 s"
        },
        if reported {
            " and 20 ms after the desk's volume moved"
        } else {
            ""
        },
        500 - phase
    );
    let mut clock = Clock::new(&kind, linux, 0.24, true, false);
    clock.fade = fade;
    clock.after_a_look(phase);
    clock.pick_default();
    clock.scene.act(Act::Told(HEADSET, 0.2));
    let mut told = Story {
        clock,
        kind,
        at: 0,
        his: 0.0,
    };
    told.sounds("the first On", 1500);
    told.clock.scene.act(Act::Told(HEADSET, 0.9));
    told.clock.pass(1500);
    told.clock.scene.act(Act::Stop);
    told.clock.scene.act(Act::Off(HEADSET));
    told.clock.pass(7000);
    told.clock.scene.act(Act::Start);
    told.clock.pass(1500);
    if stopped {
        told.clock.scene.act(Act::On(HEADSET));
        told.clock.note();
    } else {
        told.sounds("the second On", 3000);
    }
    told.clock.scene.act(Act::Stop);
    told.clock.note();
    if reported {
        told.clock.pass(gap - 20);
        told.clock.scene.act(Act::Told(DESK, 0.3));
        told.clock.pass(20);
    } else {
        told.clock.pass(gap);
    }
    told.sounds("the third On", 3000);
    told.end();
}

/// How the app itself loses the last speaker that plays.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Gone {
    Unplugged,
    /// Its device doesn't take the sound, so the app switches it off.
    Refused,
    /// Its sound ends first and the system tells that it left 30 ms later.
    Dropped,
}

/// Who changes the default before the app gave its own back.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mover {
    /// Windows, as another device is plugged in.
    Windows,
    /// Linux, as the speaker leaves and is back; it keeps a configured default that is here.
    Linux,
    Himself,
}

impl Clock {
    /// An output is back at the level it left with, and the system tells of it.
    fn comes_back(&mut self, id: &'static str) {
        let at = self.scene.gone.iter().position(|one| one.id == id);
        let back = self.scene.gone.remove(at.expect("unplugged"));
        self.scene.fake.0.borrow_mut().endpoints.push(back);
        self.scene.here.push(id);
        let levels = self.scene.levels;
        let left = levels.iter().find(|(one, _)| *one == id).unwrap().1;
        let audio = self.scene.app().audio_mut();
        audio.connect_output_as(id, id, OutputKind::BuiltIn);
        audio.set_output_level(id, left);
        self.follow = Some(self.ms + 50);
        let configured = self.scene.configured.load(Ordering::Relaxed);
        let first = first_here(&self.scene.fake);
        if self.scene.linux && !configured && self.console() != first {
            system_chooses(&self.scene.fake.0.borrow(), first, "an output is back");
            all_on(&self.scene.fake, first);
        }
        self.note();
    }

    fn default_to(&mut self, id: &str, who: &str) {
        self.scene.configured.store(true, Ordering::Relaxed);
        all_on(&self.scene.fake, id);
        CHOSEN.with_borrow_mut(|chosen| chosen.push(who.to_owned()));
        self.note();
    }

    fn reads(&mut self) -> String {
        let app = self.scene.app();
        let reads = [SPEAKERS, HEADSET, DESK].map(|id| {
            let name = id.rsplit('.').next().unwrap_or(id);
            format!("{name} {:.2}", level(app, id))
        });
        reads.join(", ")
    }

    /// The fades that run, and how many are a stream's.
    fn fades(&mut self) -> String {
        let fading = &self.scene.app().audio_mut().retiring;
        let streams = fading.iter().filter(|entry| entry.session.is_some());
        format!("{} fades, {} a stream's", fading.len(), streams.count())
    }
}

/// The last speaker is gone by the app's own hand, another may still fade, and the
/// default moves before the speaker is back and joins by itself.
#[test]
fn clock_default_moves_in_the_wait() {
    let mut failed = 0;
    for (linux, mover, picked) in [
        (false, Mover::Windows, true),
        (true, Mover::Linux, true),
        (true, Mover::Linux, false),
        (false, Mover::Himself, true),
        (true, Mover::Himself, true),
    ] {
        for gone in [Gone::Unplugged, Gone::Refused, Gone::Dropped] {
            for beside in [false, true] {
                for master in [0.0, 50.0] {
                    for (fade, away) in [(200, 100), (500, 100), (200, 600), (500, 600)] {
                        // 0.9.4 sees a drop longer than its look, so its row is what ours is held to.
                        let control = away == 600;
                        if control
                            && (gone == Gone::Refused || env!("CARGO_PKG_VERSION") != "0.9.4")
                        {
                            continue;
                        }
                        for phase in [100, 300, 460] {
                            let kind = format!(
                                "the default moved by {mover:?}, picked before {picked}, the last \
                                 speaker {gone:?}, another one's fade {beside}, Master {master}, \
                                 fade {fade}, {phase} ms after a look{}",
                                if control { ", back after 600 ms" } else { "" }
                            );
                            let scene = std::panic::AssertUnwindSafe(|| {
                                LOGGED.set(true);
                                let told = Story::new(&kind, linux, picked, master, 60.0, 0.5);
                                moves_in_the_wait(told, mover, gone, beside, fade, phase, away);
                            });
                            // The other scenes still tell their rows.
                            failed += u32::from(std::panic::catch_unwind(scene).is_err());
                        }
                    }
                }
            }
        }
    }
    assert_eq!(failed, 0, "scenes that broke off");
}

fn moves_in_the_wait(
    mut told: Story,
    mover: Mover,
    gone: Gone,
    beside: bool,
    fade: u64,
    phase: u64,
    gone_for: u64,
) {
    let clock = &mut told.clock;
    let found = clock.reads();
    clock.fade = fade;
    if gone == Gone::Refused {
        Backend::set_auto_connect(clock.scene.app(), &format!("lc:{SPEAKERS}"), true);
    }
    if mover == Mover::Windows {
        clock.scene.act(Act::UnplugQuietly(DESK));
        clock.follow = Some(clock.ms + 50);
    }
    if beside {
        clock.scene.act(Act::On(HEADSET));
    }
    clock.pass(3000);
    let all: &[&str] = if beside {
        &[SPEAKERS, HEADSET]
    } else {
        &[SPEAKERS]
    };
    clock.copy_is_on(all);
    clock.after_a_look(phase);
    if gone == Gone::Refused {
        let audio = clock.scene.app().audio_mut();
        audio.fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        audio.end_renderer(SPEAKERS);
        // The app switches it off at its next look.
        clock.pass(clock.look - clock.ms - 20);
    }
    if beside {
        clock.scene.act(Act::Off(HEADSET));
        clock.note();
        clock.pass(20);
    }
    match gone {
        Gone::Unplugged => {}
        Gone::Refused => {
            for _ in 0..100 {
                if !on(clock.scene.app()).iter().any(|id| id == SPEAKERS) {
                    break;
                }
                clock.pass(10);
            }
            clock.scene.app().audio_mut().fail_output(SPEAKERS, None);
        }
        Gone::Dropped => {
            clock.scene.app().audio_mut().end_renderer(SPEAKERS);
            clock.pass(30);
        }
    }
    clock.change("the last speaker leaves");
    CHOSEN.take();
    let left_on = on(clock.scene.app()).len();
    let drop = clock.speakers_drop(1);
    clock.note();
    let at_first = clock.fades();
    let mut hears = Hears::default();
    hears.pass(clock, 30);
    let before = clock.console();
    match mover {
        Mover::Windows => {
            clock.comes_back(DESK);
            clock.default_to(DESK, "Windows moves it to the desk as it is plugged in");
        }
        Mover::Himself => clock.default_to(DESK, "he picks the desk"),
        Mover::Linux => {}
    }
    hears.pass(clock, gone_for - 30);
    let (then, default) = (clock.fades(), clock.console());
    let away = clock.ms - clock.from;
    let switched = clock.scene.app().audio_mut().default_switch.switched();
    clock.speakers_return(1, drop);
    let mut joined = None;
    for _ in 0..600 {
        hears.pass(clock, 10);
        let playing = clock.scene.app().audio_mut().playing_ids();
        if joined.is_none() && playing.iter().any(|id| id == SPEAKERS) {
            joined = Some(clock.ms - clock.from - gone_for);
        }
    }
    let short = |id: &str| id.rsplit('.').next().unwrap_or(id).to_owned();
    let (heard, sounds) = Hears::now(clock);
    let console = clock.console();
    let audio = clock.scene.app().audio_mut();
    let streams = audio.session.is_some();
    let kept = streams && console != CABLE && audio.held_out().contains(&console);
    let peak = |hears: &Hears| hears.bins.iter().map(|one| one.0).fold(0.0, f32::max);
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.note();
    let mut after = Hears::default();
    after.pass(clock, 4000);
    let (end, ends) = Hears::now(clock);
    println!(
        "WAIT {} {} | {left_on} on, {at_first}, at its return {then}, the default {} before the \
         move and {} then, back after {away} ms, switched {switched} | moved by [{}], went [{}] | streams {streams}, kept as his pick {kept}, the \
         copy {} | settled {heard:.4} {sounds}, default {} | peak {:.4} | {} | after the Stop \
         {end:.4} {ends}, speakers at {:.2}, default {}, peak {:.4} | {} | {} | found [{found}]",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        short(&before),
        short(&default),
        CHOSEN.take().join(" then "),
        hears.moves.join(", "),
        joined.map_or("never".to_owned(), |at| format!("after {at} ms")),
        short(&console),
        peak(&hears),
        hears.spans(),
        level(clock.scene.app(), SPEAKERS),
        short(&clock.console()),
        peak(&after),
        after.spans(),
        hears.own_sound(),
    );
    told.end();
}

/// Who has the default besides the app while the last speaker is away.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Rules {
    /// Windows makes the speaker its default as it is back, as it does with headphones.
    WindowsGivesItBack,
    WindowsLeavesIt,
    LinuxPicked,
    LinuxNeverPicked,
}

/// The last speaker drops while it plays, is back after a while and joins by itself; nobody touches the default.
#[test]
fn clock_last_speaker_drops_for_a_while() {
    let mut failed = 0;
    for system in [
        Rules::WindowsGivesItBack,
        Rules::WindowsLeavesIt,
        Rules::LinuxPicked,
        Rules::LinuxNeverPicked,
    ] {
        for gone in [Gone::Unplugged, Gone::Dropped] {
            for away in [100, 300, 600, 1000, 3000] {
                for master in [0.0, 50.0] {
                    // From a look at the default, which comes every 3 s: 100, 300 and 460 ms after a look at all else.
                    for place in [100, 1300, 2960] {
                        let kind = format!(
                            "{system:?}, the last speaker {gone:?}, back after {away} ms, Master \
                             {master}, {place} ms after a look at the default"
                        );
                        let scene = std::panic::AssertUnwindSafe(|| {
                            let linux =
                                matches!(system, Rules::LinuxPicked | Rules::LinuxNeverPicked);
                            let picked = system != Rules::LinuxNeverPicked;
                            LOGGED.set(true);
                            let told = Story::new(&kind, linux, picked, master, 60.0, 0.5);
                            drops_for(told, system, gone, away, place);
                        });
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    assert_eq!(failed, 0, "scenes that broke off");
}

fn drops_for(mut told: Story, system: Rules, gone: Gone, away: u64, place: u64) {
    let clock = &mut told.clock;
    let found = clock.reads();
    clock.fade = 200;
    while clock.look % 3000 != 0 {
        clock.pass(10);
    }
    clock.after_a_look(place - if gone == Gone::Dropped { 30 } else { 0 });
    clock.copy_is_on(&[SPEAKERS]);
    if gone == Gone::Dropped {
        clock.scene.app().audio_mut().end_renderer(SPEAKERS);
        clock.pass(30);
    }
    clock.change("the last speaker leaves");
    CHOSEN.take();
    let dropped = clock.speakers_drop(1);
    clock.note();
    let mut hears = Hears::default();
    hears.pass(clock, away);
    clock.speakers_return(1, dropped);
    if system == Rules::WindowsGivesItBack {
        clock.default_to(
            SPEAKERS,
            "Windows moves it to the speakers as they are back",
        );
    }
    let mut joined = None;
    for _ in 0..600 {
        hears.pass(clock, 10);
        let playing = clock.scene.app().audio_mut().playing_ids();
        if joined.is_none() && playing.iter().any(|id| id == SPEAKERS) {
            joined = Some(clock.ms - clock.from - away);
        }
    }
    let short = |id: &str| id.rsplit('.').next().unwrap_or(id).to_owned();
    let (heard, sounds) = Hears::now(clock);
    let settled = short(&clock.console());
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.note();
    let mut after = Hears::default();
    after.pass(clock, 4000);
    let (end, _) = Hears::now(clock);
    let default = clock.console();
    let moved = CHOSEN.take();
    let last = match moved.last().map(String::as_str) {
        None => "nobody since the drop",
        Some(one) if one.starts_with("the app clears") => "the system, as the app cleared it",
        Some(one) if one.starts_with("the app") => "the app",
        Some(_) => "the system",
    };
    let his = match system {
        Rules::LinuxNeverPicked => "none picked",
        _ if default == SPEAKERS => "yes",
        _ => "no",
    };
    println!(
        "DROP {} {} | {} | the copy {} | settled {heard:.4} {sounds}, default {settled} | moved by \
         [{}], went [{}] | after the Stop {end:.4}, default {} at {:.2}, his pick {his}, last by \
         {last} | found [{found}] | {} | {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        hears.own_sound(),
        joined.map_or("never".to_owned(), |at| format!("after {at} ms")),
        moved.join(" then "),
        hears.moves.join(", "),
        short(&default),
        level(clock.scene.app(), &default),
        hears.spans(),
        after.spans(),
    );
    told.end();
}

/// Every speaker is off and its fade long over; he picks the computer's output and then switches a speaker on.
#[test]
fn clock_picks_long_after_the_last_off() {
    let mut failed = 0;
    for linux in [false, true] {
        for master in [0.0, 50.0] {
            for fade in [200, 500] {
                for wait in [1000, 3000] {
                    for on in [DESK, HEADSET] {
                        let where_to = if on == DESK {
                            "there"
                        } else {
                            "on another output"
                        };
                        let kind = format!(
                            "every speaker off for 5 s, he picks the desk, a speaker {where_to} on \
                             {wait} ms later, Master {master}, fade {fade}"
                        );
                        let scene = std::panic::AssertUnwindSafe(|| {
                            let told = Story::new(&kind, linux, true, master, 60.0, 0.5);
                            picks_long_after(told, on, fade, wait);
                        });
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    assert_eq!(failed, 0, "scenes that broke off");
}

fn picks_long_after(mut told: Story, on: &'static str, fade: u64, wait: u64) {
    let clock = &mut told.clock;
    clock.scene.act(Act::Row(on, 60.0));
    clock.fade = fade;
    clock.after_a_look(100);
    clock.scene.act(Act::Off(SPEAKERS));
    clock.pass(5000);
    let fades = clock.fades();
    clock.default_to(DESK, "he picks the desk");
    clock.pass(wait);
    let (heard, _) = Hears::now(clock);
    let before = clock.console();
    clock.change("a speaker goes on");
    CHOSEN.take();
    clock.scene.act(Act::On(on));
    clock.note();
    let mut hears = Hears::default();
    hears.pass(clock, 5000);
    let settled = clock.console();
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.note();
    let mut after = Hears::default();
    after.pass(clock, 4000);
    let (end, ends) = Hears::now(clock);
    let default = clock.console();
    println!(
        "PLAIN {} {} | at the pick {fades}; at the On {heard:.4}, default {} | after the On {} | {} | \
         default {} | after the Stop {end:.4} {ends}, default {} at {:.2} | {} | written by [{}]",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        short(&before),
        hears.spans(),
        hears.own_sound(),
        short(&settled),
        short(&default),
        level(clock.scene.app(), &default),
        after.spans(),
        CHOSEN.take().join(" then "),
    );
    told.end();
}

fn short(id: &str) -> String {
    id.rsplit('.').next().unwrap_or(id).to_owned()
}

/// Who moves the output one app plays on.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Moves {
    /// `docs/WINDOWS_AUDIO_ROUTING.md`, "Manual setup by the user": the Volume mixer's output for the app.
    HeInTheVolumeMixer,
    /// The same page, "Detect and warn": the silent output disappears and Windows moves the app to the default.
    WindowsAsItsOutputGoes,
    /// The same page, "Apps that don't move": an app sent to a speaker of its own in pavucontrol.
    HeInTheSoundSettings,
    /// `docs/PLATFORM_DIFFERENCES.md`, measured for calls: a stream whose output goes away plays on another.
    LinuxAsItsOutputGoes,
    /// `names_another_output` in `pipewire/graph.rs`: a stream that names no output follows each new default.
    LinuxAsTheDefaultChanges,
}

impl Moves {
    fn linux(self) -> bool {
        !matches!(
            self,
            Moves::HeInTheVolumeMixer | Moves::WindowsAsItsOutputGoes
        )
    }

    fn not_modelled(self) -> &'static str {
        match self {
            Moves::WindowsAsItsOutputGoes => "what Windows does to the app's own setting then",
            Moves::LinuxAsItsOutputGoes => {
                "which output PipeWire ranks first, and a move back once it returns"
            }
            _ => "nothing",
        }
    }
}

/// One app streams, the last speaker goes off without a Stop, and the app's own output moves
/// while that fade runs or long after it, before a speaker goes on.
#[test]
fn clock_one_app_moves_in_the_last_fade() {
    one_app_moves(&[(100, 50), (300, 50)]);
}

#[test]
fn clock_one_app_moves_long_after_the_last_fade() {
    one_app_moves(&[(1000, 500), (3000, 500)]);
}

/// For each time from the Off, or from the fade's end when it is a second or more, to the move and from there to the On.
fn one_app_moves(times: &[(u64, u64)]) {
    let (mut failed, mut promised) = (0, 0);
    for mover in [
        Moves::HeInTheVolumeMixer,
        Moves::WindowsAsItsOutputGoes,
        Moves::HeInTheSoundSettings,
        Moves::LinuxAsItsOutputGoes,
        Moves::LinuxAsTheDefaultChanges,
    ] {
        for master in [0.0, 50.0] {
            for fade in [200, 500] {
                for &(at, gap) in times {
                    for there in [true, false] {
                        let from = if at < 1000 {
                            "the Off"
                        } else {
                            "the fade's end"
                        };
                        let kind = format!(
                            "one app, moved by {mover:?} {at} ms after {from}, a speaker on where it \
                             plays {there} {gap} ms later, Master {master}, fade {fade}"
                        );
                        let at = if at < 1000 { at } else { at + fade };
                        let scene = std::panic::AssertUnwindSafe(|| {
                            one_app_moves_at(&kind, mover, master, fade, (at, gap), there);
                        });
                        promised += 1;
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// He moves the one app back to the speakers it streams to while another app holds the headset, which is on too.
#[test]
fn clock_one_app_moved_back_where_the_copy_plays() {
    let (mut failed, mut promised) = (0, 0);
    for linux in [false, true] {
        for phase in [100, 400] {
            let scene = std::panic::AssertUnwindSafe(|| moved_back_at(linux, phase));
            promised += 1;
            failed += u32::from(std::panic::catch_unwind(scene).is_err());
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

fn moved_back_at(linux: bool, phase: u64) {
    QUIET.set(true);
    let kind = format!(
        "one app, moved by Himself back to the speakers it streams to with the headset held by \
         another app, {phase} ms after a look"
    );
    let mut clock = Clock::new(&kind, linux, 0.6, true, true);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    clock.one_app = true;
    clock.aimed = linux.then_some(CABLE);
    clock.app_plays();
    let audio = clock.scene.app().audio_mut();
    audio.fail_output(HEADSET, Some(BackendError::DeviceBusy));
    clock.pass(1000);
    clock.scene.act(Act::On(SPEAKERS));
    clock.scene.act(Act::On(HEADSET));
    clock.pass(5000);
    let playing = clock.scene.app().audio_mut().playing_ids();
    clock.premise(playing == [SPEAKERS], "not the speakers alone play");
    clock.premise(clock.sounds_at() == CABLE, "the app isn't on the cable");
    clock.after_a_look(phase);
    clock.change("he moves the app back");
    if let Some(fake) = &clock.apps {
        let speakers = crate::audio::app_output::render_interface(SPEAKERS);
        for role in [Role::Console, Role::Multimedia] {
            fake.0.borrow_mut().put("player.exe", role, &speakers);
        }
    } else {
        clock.aimed = Some(SPEAKERS);
    }
    clock.app_plays();
    let mut waits = Hears::default();
    waits.pass(&mut clock, 6000);
    let (heard, sounds) = Hears::now(&mut clock);
    clock.change("the other app lets the headset go");
    clock.scene.app().audio_mut().fail_output(HEADSET, None);
    let mut hears = Hears::default();
    hears.pass(&mut clock, 6000);
    let (then, plays) = Hears::now(&mut clock);
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.note();
    clock.app_plays();
    let mut after = Hears::default();
    after.pass(&mut clock, 4000);
    println!(
        "ONEAPP {} {} | {} | {} | ends at {heard:.4} {sounds} | the headset let go {} | {} | ends at \
         {then:.4} {plays} | after the Stop {} | {} | the app's setting {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        waits.spans(),
        waits.own_sound(),
        hears.spans(),
        hears.own_sound(),
        after.spans(),
        after.own_sound(),
        clock.app_setting(),
    );
    clock.end();
}

fn one_app_moves_at(
    kind: &str,
    mover: Moves,
    master: f64,
    fade: u64,
    (at, gap): (u64, u64),
    there: bool,
) {
    QUIET.set(true);
    let mut clock = Clock::new(kind, mover.linux(), 0.6, true, true);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(master));
    if mover == Moves::LinuxAsItsOutputGoes {
        clock.aimed = Some(DESK);
    }
    clock.one_app = true;
    clock.app_plays();
    clock.pass(1000);
    clock.scene.act(Act::On(SPEAKERS));
    clock.pass(5000);
    let plays = clock.copy_or_held(SPEAKERS);
    clock.linux_moves_no_app();
    let streaming = clock.sounds_at();
    clock.fade = fade;
    clock.after_a_look(100);
    clock.change("Off");
    clock.scene.act(Act::Off(SPEAKERS));
    clock.note();
    clock.app_plays();
    let mut waits = Hears::default();
    waits.pass(&mut clock, at);
    let (before, fades) = (clock.sounds_at(), clock.fades());
    let to = match mover {
        Moves::HeInTheVolumeMixer => {
            let fake = clock.apps.as_ref().expect("Windows");
            for role in [Role::Console, Role::Multimedia] {
                let desk = crate::audio::app_output::render_interface(DESK);
                fake.0.borrow_mut().put("player.exe", role, &desk);
            }
            DESK
        }
        Moves::WindowsAsItsOutputGoes => {
            clock.scene.act(Act::UnplugQuietly(CABLE));
            clock.follow = Some(clock.ms + 50);
            SPEAKERS
        }
        Moves::HeInTheSoundSettings => {
            clock.aimed = Some(DESK);
            DESK
        }
        Moves::LinuxAsItsOutputGoes => {
            clock.scene.act(Act::UnplugQuietly(DESK));
            clock.follow = Some(clock.ms + 50);
            SPEAKERS
        }
        Moves::LinuxAsTheDefaultChanges => {
            clock.default_to(DESK, "he picks the desk");
            DESK
        }
    };
    clock.app_plays();
    let moved = clock.sounds_at();
    assert_eq!(moved, to, "{kind}: the app plays elsewhere");
    waits.pass(&mut clock, gap);
    let (at_the_on, own_setting) = (clock.fades(), clock.app_setting());
    clock.change("a speaker goes on");
    clock.scene.act(Act::On(if there { to } else { HEADSET }));
    clock.note();
    clock.app_plays();
    let mut hears = Hears::default();
    hears.pass(&mut clock, 5000);
    let (heard, sounds) = Hears::now(&mut clock);
    let audio = clock.scene.app().audio_mut();
    let streams = audio.session.is_some();
    let held = audio
        .held_out()
        .iter()
        .map(|id| short(id))
        .collect::<Vec<_>>();
    let recorded = audio.app_redirect.record().is_some();
    let (settled, setting) = (clock.sounds_at(), clock.app_setting());
    let kept = if mover.linux() {
        "none to keep, no app is moved on Linux".to_owned()
    } else {
        format!("{}", streams && settled == to && setting == own_setting)
    };
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.note();
    clock.app_plays();
    let mut after = Hears::default();
    after.pass(&mut clock, 4000);
    println!(
        "ONEAPP {} {} | not modelled: {} | {plays}, played on {} while it streamed, {} before the move, {fades}; \
         on {} by it, at the On {at_the_on} | kept as his pick {kept}, recorded {recorded} | since the \
         Off {} | {} | after \
         the On {} | {} | settled {heard:.4} {sounds}, the app on {}, its setting {setting}, held out \
         {held:?} | after the Stop the app on {}, its setting {}, default {} | {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        mover.not_modelled(),
        short(&streaming),
        short(&before),
        short(&moved),
        waits.spans(),
        waits.own_sound(),
        hears.spans(),
        hears.own_sound(),
        short(&settled),
        short(&clock.sounds_at()),
        clock.app_setting(),
        short(&clock.console()),
        after.spans(),
    );
    clock.end();
}

impl Clock {
    /// Where the computer's own sound is: the one app's output, or the default.
    fn sounds_at(&self) -> String {
        let console = self.console();
        if !self.one_app {
            return console;
        }
        let set = self.apps.as_ref().map_or_else(
            || self.aimed.unwrap_or_default().to_owned(),
            |fake| fake.0.borrow().output("player.exe", Role::Console),
        );
        let fake = self.scene.fake.0.borrow();
        let here = fake.endpoints.iter().map(|one| &one.id);
        let mut named = here.filter(|id| set.contains(id.as_str()));
        named.next().cloned().unwrap_or(console)
    }

    fn app_setting(&self) -> String {
        let Some(fake) = &self.apps else {
            return self.aimed.map_or("none".to_owned(), short);
        };
        let set = fake.0.borrow().output("player.exe", Role::Console);
        let outputs = [SPEAKERS, HEADSET, DESK, CABLE];
        let named = outputs.into_iter().find(|id| set.contains(*id));
        named.map_or("none".to_owned(), short)
    }

    /// The one app's sound moves to where it plays now, and Windows tells of the new session.
    fn app_plays(&mut self) {
        let to = self.sounds_at();
        if !self.one_app || self.app_on.as_ref() == Some(&to) {
            return;
        }
        let was = self.app_on.replace(to.clone());
        if was.as_deref() == Some(CABLE) {
            self.own_back.get_or_insert(self.ms - self.from);
        }
        let windows = self.apps.is_some();
        let audio = self.scene.app().audio_mut();
        if let Some(was) = was {
            audio.pause_on(PLAYER, &was);
        }
        if windows {
            audio.open_session(PLAYER, &to);
            Backend::follow_new_sessions(self.scene.app());
            self.scene.hold_clock();
        } else {
            audio.play_on(PLAYER, &to);
        }
        self.note();
    }
}

/// He switches the last speaker off without a Stop: how long the computer's own sound
/// plays there at the level he raised it to before the found one is back (S491).
#[test]
fn clock_found_level_after_the_last_off() {
    for linux in [false, true] {
        for app in [false, true] {
            for fade in [200, 500] {
                for phase in (0..500).step_by(50) {
                    for ends in [Ends::Off, Ends::BothOff, Ends::OffThenStop] {
                        last_off(linux, app, fade, phase, ends);
                    }
                }
            }
        }
    }
}

/// How the last sound ends.
#[derive(Clone, Copy, PartialEq)]
enum Ends {
    /// One speaker played, and he switches it off.
    Off,
    /// The headset goes off 40 ms before the speakers.
    BothOff,
    /// The speakers go off beside a desk another app holds, and he stops 40 ms later.
    OffThenStop,
}

fn last_off(linux: bool, app: bool, fade: u64, phase: u64, ends: Ends) {
    QUIET.set(true);
    let source = if app { "one app" } else { "the whole system" };
    let beside = match ends {
        Ends::Off => "",
        Ends::BothOff => ", an older speaker still fades",
        Ends::OffThenStop => ", an older speaker still fades at his Stop",
    };
    let name = format!(
        "{source}{beside}, found 0.40 raised to 0.90, fade {fade}, Off {phase} ms after a look"
    );
    let mut clock = Clock::new(&name, linux, 0.6, true, app);
    clock.scene.act(Act::Told(SPEAKERS, 0.4));
    clock.scene.take(Act::On(SPEAKERS));
    match ends {
        Ends::Off => {}
        Ends::BothOff => clock.scene.take(Act::On(HEADSET)),
        Ends::OffThenStop => {
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(DESK, Some(BackendError::DeviceBusy));
            clock.scene.take(Act::On(DESK));
        }
    }
    clock.scene.take(Act::Start);
    clock.pass(3000);
    match ends {
        Ends::BothOff => clock.copy_is_on(&[SPEAKERS, HEADSET]),
        _ => clock.copy_is_on(&[SPEAKERS]),
    }
    clock.scene.act(Act::Told(SPEAKERS, 0.9));
    clock.pass(3000);
    clock.fade = fade;
    clock.after_a_look(phase);
    if ends == Ends::BothOff {
        clock.scene.act(Act::Off(HEADSET));
        clock.pass(40);
    }
    clock.change("Off");
    clock.scene.act(Act::Off(SPEAKERS));
    if ends == Ends::OffThenStop {
        clock.pass(40);
        clock.scene.act(Act::Stop);
    }
    let fading = clock.scene.app().audio_mut().retiring.len();
    clock.premise(fading > 0, "nothing fades as the last sound ends");
    clock.note();
    let mut hears = Hears::default();
    let (mut loud, mut own_app, mut most, mut back) = (Vec::new(), 0, 0.0_f32, None);
    for at in 0..300_u64 {
        let read = level(clock.scene.app(), SPEAKERS);
        if clock.console() == SPEAKERS && read > 0.41 {
            loud.push(at * 10);
            most = most.max(read);
            let routed = clock.apps.as_ref().map(|fake| {
                let fake = fake.0.borrow();
                fake.output("player.exe", Role::Console)
            });
            if app && routed.is_some_and(|output| output.is_empty()) {
                own_app += 10;
            }
        }
        if back.is_none() && read <= 0.41 {
            back = Some(at * 10);
        }
        hears.pass(&mut clock, 10);
    }
    println!(
        "LAST {} {} | {} ms at {most:.2}, from {:?} to {:?} | the app's own {own_app} ms | the \
         level back {:?} | went [{}] | ends at {:.2} on {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        loud.len() * 10,
        loud.first(),
        loud.last(),
        back,
        hears.moves.join(", "),
        level(clock.scene.app(), SPEAKERS),
        clock.console(),
    );
    clock.end();
}

/// He switches the last speaker off, picks the speakers as the computer's output and switches them on,
/// while another app holds them or not. The Den's form is order 135, which picked the headset before.
#[test]
fn clock_told_he_switches_on_the_speakers_he_picked() {
    for linux in [false, true] {
        for last in [HEADSET, "den"] {
            for busy in [true, false] {
                for fade in [20, 200, 500] {
                    for phase in [100, 400] {
                        for wait in [100, 300, 1000, 3000, 10_000] {
                            on_after_a_pick(linux, last, busy, false, fade, phase, wait);
                        }
                    }
                }
            }
        }
    }
}

/// The other app lets the speakers go while AudioSync streams.
#[test]
fn clock_told_another_app_lets_the_speakers_go() {
    for linux in [false, true] {
        for last in [HEADSET, "den"] {
            for fade in [20, 200, 500] {
                for phase in [100, 400] {
                    for wait in [100, 300, 1000, 3000, 10_000] {
                        on_after_a_pick(linux, last, true, true, fade, phase, wait);
                    }
                }
            }
        }
    }
}

fn on_after_a_pick(
    linux: bool,
    last: &'static str,
    busy: bool,
    lets_go: bool,
    fade: u64,
    phase: u64,
    wait: u64,
) {
    QUIET.set(true);
    let kind = format!(
        "{}he picks the speakers and switches them on {wait} ms later, the speakers {}, {} off before, \
         fade {fade}, next look {} ms after the Off",
        if lets_go { "another app lets go: " } else { "" },
        if busy { "held by another app" } else { "free" },
        if last == HEADSET {
            "the headset"
        } else {
            "the Den"
        },
        500 - phase
    );
    let mut clock = Clock::new(&kind, linux, 0.6, true, false);
    if busy {
        clock.scene.act(Act::Busy(SPEAKERS, true));
    }
    clock.scene.act(Act::On(last));
    if last == "den" {
        clock.pass(500);
        let den = clock.scene.den.clone();
        clock.scene.sender.state(&den, SpeakerState::Playing);
    }
    clock.pass(5000);
    clock.copy_is_on(if last == HEADSET { &[HEADSET] } else { &[] });
    assert_eq!(clock.console(), CABLE, "{kind}: the default stays");
    clock.fade = fade;
    let mut told = Story {
        clock,
        kind,
        at: 0,
        his: 0.2,
    };
    if last == "den" {
        told.clock.after_a_look(phase + 400);
        told.step("he picks the headset", |clock| clock.pick_default(), 100);
    } else {
        told.clock.after_a_look(phase);
    }
    told.act(Act::Off(last), 100);
    told.step(
        "he picks the speakers and sets 0.2",
        |clock| {
            clock.scene.configured.store(true, Ordering::Relaxed);
            all_on(&clock.scene.fake, SPEAKERS);
            clock.scene.act(Act::Told(SPEAKERS, 0.2));
        },
        wait,
    );
    told.act(Act::On(SPEAKERS), 12_000);
    let audio = told.clock.scene.app().audio_mut();
    assert!(
        !busy || audio.playing_ids().is_empty(),
        "{}: {:?}",
        told.kind,
        audio.playing_ids()
    );
    if lets_go {
        told.act(Act::Busy(SPEAKERS, false), 5000);
    }
    told.act(Act::Stop, 4000);
    told.end();
}

/// His only speaker is unplugged while it plays, and then the next output.
#[test]
fn clock_told_he_unplugs_his_only_speaker() {
    let forms = [(true, true), (true, false), (false, true), (false, false)];
    for (mute, picked) in forms {
        for linux in [false, true] {
            let low = if mute { "muted" } else { "Master and row low" };
            let default = if picked {
                "he picked the speakers as the default before"
            } else {
                "he never picked a default"
            };
            let kind = &format!("a plain day, {low}, {default}");
            let mut told = Story::new(
                kind,
                linux,
                picked,
                80.0,
                if mute { 57.0 } else { 10.0 },
                0.84,
            );
            if mute {
                told.act(Act::Master(0.0), 1500);
            }
            unplugs_two(told);
        }
    }
}

/// The same after a crash with the settings file unread, as in order 521, and the same steps without one.
#[test]
fn clock_told_after_a_crash_he_unplugs_his_only_speaker() {
    let forms = [(true, false), (true, true), (false, false), (false, true)];
    for (pick, (crash, linux)) in [None, Some(DESK), Some(HEADSET)]
        .into_iter()
        .flat_map(|pick| forms.map(|form| (pick, form)))
    {
        let first = if crash {
            "a crash first"
        } else {
            "no crash first"
        };
        let kind = &match pick {
            Some(DESK) => format!("{first}, he picked the desk before"),
            Some(_) => format!("{first}, he picked the headset before"),
            None if crash => first.to_owned(),
            None => format!("{first}, he never picked a default"),
        };
        let mut told = Story::after_a_pick(pick, kind, linux, pick.is_some(), 80.0, 57.0, 0.84);
        if crash {
            told.step(
                "a crash, the file unread",
                |clock| {
                    clock.scene.act(Act::Kill(true));
                    clock.shown = None;
                },
                3000,
            );
            told.act(Act::ReadFile, 12_000);
        } else {
            told.step("no crash", |_| {}, 3000);
            told.step("nothing", |_| {}, 12_000);
        }
        told.act(Act::Row(SPEAKERS, 10.0), 500);
        told.act(Act::Master(0.0), 500);
        told.act(Act::On(HEADSET), 1500);
        told.act(Act::Master(80.0), 1500);
        told.act(Act::Off(HEADSET), 1500);
        told.clock.copy_is_on(&[SPEAKERS]);
        if pick.is_some() {
            told.unplug(SPEAKERS, 8000);
            told.end();
        } else {
            unplugs_two(told);
        }
    }
}

/// He starts with every speaker off and then switches on the computer's default output, whose copy never starts.
#[test]
fn clock_told_he_starts_with_none_on_and_the_default_whose_copy_fails() {
    QUIET.set(true);
    let fails = [
        ("another app holds it", BackendError::DeviceBusy),
        ("it refuses the format", BackendError::UnsupportedFormat),
    ];
    for (why, error) in fails {
        for linux in [false, true] {
            // PipeWire reports no output as held by another app.
            if linux && matches!(error, BackendError::DeviceBusy) {
                continue;
            }
            let kind = format!("every speaker off at Start, {why}");
            let mut clock = Clock::new(&kind, linux, 0.6, true, false);
            clock.pass(1000);
            assert_eq!(clock.console(), SPEAKERS, "{kind}: plays elsewhere");
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(SPEAKERS, Some(error.clone()));
            clock.change("the Start");
            let mut told = Story {
                clock,
                kind,
                at: 0,
                his: 0.0,
            };
            for (act, ms) in [(Act::Start, 3000), (Act::On(SPEAKERS), 8000)] {
                told.act(act, ms);
            }
            told.end();
        }
    }
}

/// Streaming since a Start with no speaker on, `start` ms of it heard, the app's own log kept.
fn none_on_since_the_start(what: &str, linux: bool, app: bool, start: u64) -> Story {
    LOGGED.set(true);
    let (silent, app_says) = (!NO_SILENT.take(), if app { ", one app" } else { "" });
    let kind = format!("every speaker off at Start, {what}{app_says}");
    let mut clock = Clock::new(&kind, linux, 0.6, silent, app);
    if app {
        clock.one_app = true;
        clock.app_plays();
    }
    clock.scene.act(Act::UnplugQuietly(HEADSET));
    clock.pass(1000);
    assert_eq!(clock.console(), SPEAKERS, "{kind}: plays elsewhere");
    clock.change("the Start");
    let mut told = Story {
        clock,
        kind,
        at: 0,
        his: 0.0,
    };
    told.act(Act::Start, start);
    told
}

thread_local! {
    /// The next scene has no silent output, so what is on by the computer's own sound stays on by it.
    static NO_SILENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The one app follows its move to the silent output, where it had a session already: no notice of a new one, so the next look tells.
/// Returns whether AudioSync moved it.
fn app_follows_its_move(clock: &mut Clock) -> bool {
    let moved = clock.sounds_at() == CABLE;
    clock.app_on = Some(CABLE.to_owned());
    let audio = clock.scene.app().audio_mut();
    audio.move_session(PLAYER, SPEAKERS, CABLE);
    // Seconds pass between two looks at who plays where, which the scene's clock doesn't move.
    audio.routing.last_check = None;
    moved
}

/// Whether the speakers are on, and left to the computer's own sound there.
fn on_by_the_own_sound(clock: &mut Clock) -> (bool, bool) {
    let outputs = clock.scene.app().audio_mut().outputs();
    let on = outputs.iter().find(|one| one.id == SPEAKERS);
    on.map_or((false, false), |one| (one.enabled, one.plays_original))
}

/// The systems, and on Windows one app as the source too: Linux moves no app, so it has no such row.
const SOURCES: [(bool, bool); 3] = [(false, false), (false, true), (true, false)];

/// What the app's own log holds so far.
fn app_log() -> String {
    PLAY_LOG.with_borrow(|kept| {
        let (log, dir) = kept.as_ref().expect("the app's log is kept");
        assert!(log.flush(Duration::from_secs(10)), "the log is written");
        std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default()
    })
}

/// Ends the scene, its premise told from the app's log since the first copy that could not start.
fn ends_with_premise(told: Story, met: impl FnOnce(&str, &str) -> (bool, String)) {
    let log = app_log();
    let refused = log.find(" could not start: ").unwrap_or(log.len());
    let (met, how) = met(&log[..refused], &log[refused..]);
    println!(
        "PREMISE {} {} | {} | {}, {how}",
        env!("CARGO_PKG_VERSION"),
        told.clock.name,
        told.at,
        if met { "met" } else { "not met" }
    );
    told.end();
}

/// A Cast speaker appears in the very look that finds the default's copy refused, and its news stands before the failure's.
#[test]
fn clock_told_a_cast_speaker_appears_as_the_default_fails() {
    let what = "a Cast speaker appears in the look its copy fails";
    cast_news_as_the_default_fails(what, "Cast speakers changed", |cast| {
        let port = audiosync_cast::discovery::DEVICE_PORT;
        cast.announce("fedcba9876543210fedcba9876543210", "Den TV", port);
    });
}

/// The same with the Cast sender that stops in that look, whose news ends an idle session too.
#[test]
fn clock_told_the_cast_sender_stops_as_the_default_fails() {
    let what = "the Cast sender stops in the look its copy fails";
    cast_news_as_the_default_fails(what, "Cast sender stopped", |cast| {
        cast.state().sender_failed = true;
    });
}

fn cast_news_as_the_default_fails(what: &str, said: &str, news: fn(&FakeCast)) {
    QUIET.set(true);
    for (linux, app) in SOURCES {
        let mut told = none_on_since_the_start(what, linux, app, 2990);
        let on = "On(speakers), 10 ms before a look";
        let mut by_own = true;
        let does = |clock: &mut Clock| {
            let audio = clock.scene.app().audio_mut();
            // Windows tries a copy inside the On, so another app holds the output then and lets it go for that look.
            let first = [BackendError::UnsupportedFormat, BackendError::DeviceBusy];
            audio.fail_output(SPEAKERS, Some(first[usize::from(!linux && !app)].clone()));
            clock.scene.act(Act::On(SPEAKERS));
            if app {
                by_own = on_by_the_own_sound(clock) == (true, true) && app_follows_its_move(clock);
            }
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
            audio.busy.values_mut().for_each(|left| *left = 1);
            // The On ends with a look of its own, so the news comes after it.
            news(&clock.scene.cast);
        };
        told.step(on, does, 8000);
        ends_with_premise(told, |_, since| {
            // The try is logged at once and a look's events together at its end, so what stands between is of one look.
            let events = since.split("event: ").skip(1);
            let events = events.map(|event| event.lines().next().unwrap_or_default());
            let mut events: Vec<&str> = events.collect();
            let cast = events.iter().position(|one| one.contains(said));
            let fails = events.iter().position(|one| one.contains(" failed: "));
            let met = by_own && cast.is_some() && fails.is_some() && cast < fails;
            events.truncate(fails.map_or(4, |at| at + 1));
            let how = format!("the events after the refusal {events:?}");
            let own = if app {
                format!("left to the app's own sound {by_own}, ")
            } else {
                String::new()
            };
            (met, own + &how)
        });
    }
}

/// The default he just switched on is back under a new id before its copy was tried, and the copy fails there.
#[test]
fn clock_told_the_default_is_back_under_a_new_id_and_fails() {
    QUIET.set(true);
    for (linux, app) in SOURCES {
        let what = "the default is back under a new id and its copy fails";
        NO_DESK.set(true);
        let mut told = none_on_since_the_start(what, linux, app, 3000);
        let (mut listed, mut app_moved) = (None, true);
        let does = |clock: &mut Clock| {
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(DESK, Some(BackendError::UnsupportedFormat));
            if !linux && !app {
                audio.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
            }
            clock.scene.act(Act::On(SPEAKERS));
            listed = Some(on_by_the_own_sound(clock));
            app_moved = !app || app_follows_its_move(clock);
            clock.scene.act(Act::UnplugQuietly(SPEAKERS));
            let mut moved = clock.scene.gone.pop().expect("unplugged");
            moved.id = DESK.to_owned();
            clock.scene.fake.0.borrow_mut().endpoints.push(moved);
            clock.scene.here.push(DESK);
            let audio = clock.scene.app().audio_mut();
            audio.connect_output_as(DESK, SPEAKERS, OutputKind::BuiltIn);
            audio.set_output_level(DESK, 0.3);
            clock.follow = Some(clock.ms + 50);
        };
        told.step("On(speakers), back as the desk at once", does, 8000);
        ends_with_premise(told, |before, since| {
            let moved = before.contains(" takes over the settings of ");
            let refused = since.starts_with(" could not start: ");
            let (on, own) = listed.unwrap_or_default();
            let how = format!(
                "as the id changed it was on {on} and left to the computer's own sound {own}, its settings moved before the refusal {moved}, refused {refused}"
            );
            (
                on && own == (linux || app) && app_moved && moved && refused,
                how,
            )
        });
    }
}

/// The default he just switched on is unplugged for good before its copy was tried; then another is refused, and its own Off comes, as a zone sends it.
#[test]
fn clock_told_the_default_he_switched_on_never_comes_back() {
    QUIET.set(true);
    for (linux, app) in SOURCES {
        let what = "the default is unplugged for good before its copy is tried";
        let mut told = none_on_since_the_start(what, linux, app, 3000);
        let (mut listed, mut app_moved) = (None, true);
        let does = |clock: &mut Clock| {
            let audio = clock.scene.app().audio_mut();
            audio.fail_output(DESK, Some(BackendError::UnsupportedFormat));
            if !linux && !app {
                audio.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
            }
            clock.scene.act(Act::On(SPEAKERS));
            listed = Some(on_by_the_own_sound(clock));
            app_moved = !app || app_follows_its_move(clock);
            clock.scene.act(Act::UnplugQuietly(SPEAKERS));
            clock.follow = Some(clock.ms + 50);
        };
        told.step("On(speakers), unplugged for good at once", does, 8000);
        told.act(Act::On(DESK), 8000);
        let stays = told.clock.scene.app().audio_mut().enabled_outputs();
        told.act(Act::Off(SPEAKERS), 8000);
        ends_with_premise(told, |_, since| {
            let refused = since.starts_with(" could not start: ");
            let (on, own) = listed.unwrap_or_default();
            let how = format!(
                "as it was unplugged it was on {on} and left to the computer's own sound {own}, the desk refused {refused}, still on then {stays:?}"
            );
            (
                on && own == (linux || app) && app_moved && refused && stays == [SPEAKERS],
                how,
            )
        });
    }
}

/// He switches a Cast speaker that still connects off, the only one left on once the speakers' copy was refused, before the look that tells it.
#[test]
fn clock_told_he_switches_a_connecting_cast_speaker_off_before_the_refusal_is_told() {
    QUIET.set(true);
    for (linux, app) in [(false, true), (true, false)] {
        NO_SILENT.set(true);
        let what = "a connecting Cast speaker goes off before the refusal is told";
        let mut told = none_on_since_the_start(what, linux, app, 3000);
        let audio = told.clock.scene.app().audio_mut();
        audio.fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        told.act(Act::On(SPEAKERS), 3000);
        let listed = on_by_the_own_sound(&mut told.clock);
        told.act(Act::On("kitchen"), 3000);
        let picks = |clock: &mut Clock| {
            clock.default_to(DESK, "he picks another default");
            clock.follow = Some(clock.ms + 50);
        };
        let picked = app_log().len();
        told.step(
            "he picks the desk as the default, 100 ms before his Off",
            picks,
            100,
        );
        let speakers = told.clock.scene.app().audio_mut().cast_speakers();
        let connects = speakers
            .iter()
            .any(|one| one.enabled && one.status == crate::audio::backend::CastStatus::Connecting);
        told.act(Act::Off("kitchen"), 8000);
        ends_with_premise(told, |before, since| {
            // The Cast speakers' own line: what the app says of his switches goes to no log here.
            let his_off = "Cast: Kitchen switched off";
            let refused = before.ends_with(&format!("({SPEAKERS})"));
            let news = since.find(&format!("({SPEAKERS}) failed: "));
            // 0.9.4 on Linux hears of a moved default at its next look only, so there the copy is refused after that Off.
            let late = linux && env!("CARGO_PKG_VERSION") == "0.9.4" && before.contains(his_off);
            let untold = match (since.find(his_off), news) {
                (Some(off), Some(news)) => off < news,
                (None, Some(_)) => late,
                _ => false,
            };
            let met = listed == (true, true) && connects && refused && untold;
            if !met {
                let log = [before, since].concat();
                let said = ["Cast: ", "could not start", " failed: "];
                let lines = log[picked..].lines();
                let lines = lines.filter(|line| said.iter().any(|one| line.contains(one)));
                for line in lines.take(20) {
                    println!("THE APP'S LOG {} | {line}", env!("CARGO_PKG_VERSION"));
                }
            }
            let how = format!(
                "the speakers on and left to the own sound {listed:?}, the Cast speaker connects {connects}, the speakers refused {refused}, in 0.9.4 on Linux after his Off {late}, told after it {untold}"
            );
            (met, how)
        });
    }
}

/// The one app's own output on and off again before its copy is tried, as order 354 does with the whole system on Linux.
#[test]
fn clock_told_the_one_app_s_output_on_and_off_again_at_once() {
    QUIET.set(true);
    let what = "the default on and off again at once";
    let mut told = none_on_since_the_start(what, false, true, 3000);
    // Its session stays listed at the speakers, as until the next look at who plays where.
    told.clock.app_on = Some(CABLE.to_owned());
    let (mut listed, mut moved) = ((false, false), false);
    let does = |clock: &mut Clock| {
        clock.scene.act(Act::On(SPEAKERS));
        listed = on_by_the_own_sound(clock);
        moved = clock.sounds_at() == CABLE;
    };
    told.step("On(speakers)", does, 100);
    let copies = told.clock.scene.app().audio_mut().playing_ids();
    told.act(Act::Off(SPEAKERS), 8000);
    ends_with_premise(told, |_, _| {
        let how = format!(
            "the speakers on and left to the app's own sound {listed:?}, the app moved {moved}, copies before the Off {copies:?}"
        );
        (listed == (true, true) && moved && copies.is_empty(), how)
    });
}

/// Auto-connect starts the stream for the computer's default output as it is plugged in, and its copy never starts.
#[test]
fn clock_told_auto_connect_brings_a_default_that_fails() {
    QUIET.set(true);
    for linux in [false, true] {
        let kind = "auto-connect brings the default, it refuses the format".to_owned();
        let mut clock = Clock::new(&kind, linux, 0.6, true, false);
        clock.scene.act(Act::Auto(SPEAKERS));
        clock.pass(1000);
        assert_eq!(clock.console(), SPEAKERS, "{kind}: plays elsewhere");
        let audio = clock.scene.app().audio_mut();
        audio.fail_output(SPEAKERS, Some(BackendError::UnsupportedFormat));
        clock.change("the speakers leave");
        let mut told = Story {
            clock,
            kind,
            at: 0,
            his: 0.0,
        };
        told.unplug(SPEAKERS, 3000);
        told.step(
            "the speakers are back, the default again",
            |clock| {
                clock.comes_back(SPEAKERS);
                if !clock.scene.linux {
                    clock.default_to(SPEAKERS, "Windows moves it back");
                }
            },
            8000,
        );
        told.end();
    }
}

fn unplugs_two(mut told: Story) {
    told.unplug(SPEAKERS, 2500);
    let next = match told.clock.console() {
        id if id == DESK => DESK,
        _ => HEADSET,
    };
    told.unplug(next, 8000);
    told.end();
}

/// What comes after he moved the sound to the headset, inside a fade that is no stream's.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Then {
    /// The last speaker off, and his own On.
    HisOn,
    /// The last speaker off, and his own Start.
    HisStart,
    /// The last speaker off, and the den connects by itself.
    Joins,
    /// One of two speakers off, and the source changes and back.
    SourceAndBack,
    /// The same with no fade running.
    SourceAndBackLater,
    /// The last speaker is unplugged, the stream runs on, and the den connects by itself.
    LostThenJoins,
    /// The on-demand rule lets the last speaker go, the stream runs on, and another goes on.
    LetGoThenOn,
    /// The same with no fade running.
    LostThenJoinsLater,
    /// The last speaker is unplugged, and the silent output that was missing is back before another connects.
    SilentIsBack,
    /// The silent output was his default, the last speaker is unplugged, and he picks another before one connects.
    SilentWasHis,
    /// As [`Then::LostThenJoins`], where the system moves the default to a headset that is plugged in, if it does.
    SystemThenLost,
    /// The two again, and he leaves by picking the desk instead of the Stop.
    LostThenPicks,
    SystemThenPicks,
    /// He never picked a default, and Linux moves it as the speakers are back; then as [`Then::LostThenJoins`].
    LinuxThenLost,
    /// His move is older than the fade: the desk is the last speaker off, then his own On of the headset.
    DeskThenOn,
    /// The same, and the den connects by itself.
    DeskThenJoins,
    /// The last speaker is unplugged and the stream runs on, with none that joins.
    LostAlone,
    /// The on-demand rule lets the last speaker go and none goes on.
    LetGoAlone,
    /// The desk off and the den, the last, right after it, so the desk's fade outlives the stream's; then his own On.
    TwoOffThenOn,
    /// The same, and his own Start.
    TwoOffThenStart,
    /// The same, and his Stop 20 ms after his On.
    TwoOffThenOnThenStop,
    /// The last speaker is unplugged, the stream runs on, and he stops it in the fade.
    LostThenStop,
    /// The on-demand rule lets the last speaker go, another goes on, and he stops 20 ms later.
    LetGoThenOnThenStop,
}

type AppDisk = crate::audio::app_output::tests::Shared<crate::audio::app_output::tests::Store>;

/// The app of a paused call: the output AudioSync put it on, where he moves it before the Off, and where after the next act.
#[derive(Clone, Copy)]
struct CallPlan {
    pinned: &'static str,
    first: Option<&'static str>,
    then: Option<&'static str>,
}

/// What he moved of the one app.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Moved {
    Both,
    OneRole(Role),
    /// Also a paused app's output that AudioSync had moved for a call.
    AndTheCall,
    Nothing,
}

/// Where the regular look at the one app's output falls.
#[derive(Clone, Copy, PartialEq, Debug)]
enum AppLook {
    InTheFade,
    JustBefore,
    NotDue,
}

impl AppLook {
    fn said(self) -> &'static str {
        match self {
            AppLook::InTheFade => "the app's look in the fade",
            AppLook::JustBefore => "the app's look just before the Off",
            AppLook::NotDue => "no look of the app due",
        }
    }

    /// From the Off to that look, in ms.
    fn after(self, fade: u64) -> i64 {
        match self {
            AppLook::InTheFade => fade as i64 / 2,
            AppLook::JustBefore => -100,
            AppLook::NotDue => -1600,
        }
    }

    /// From a look of the app at everything to the Off, so that one falls there.
    fn phase(self, fade: u64) -> u64 {
        match self {
            AppLook::InTheFade => 500 - fade / 2,
            _ => 100,
        }
    }
}

impl Then {
    fn said(self) -> &'static str {
        match self {
            Then::HisOn => "a, his own On",
            Then::HisStart => "a, his own Start",
            Then::Joins => "c, another joins",
            Then::SourceAndBack => "b, the source changes and back",
            Then::SourceAndBackLater => "b control, the source changes and back with no fade",
            Then::LostThenJoins => "e, the last is lost and another joins",
            Then::LetGoThenOn => "e, the last is let go and another goes on",
            Then::LostThenJoinsLater => {
                "e control, the last is lost and another joins with no fade"
            }
            Then::SilentIsBack => "f, the silent output is back",
            Then::SilentWasHis => "g, the silent output was his default",
            Then::SystemThenLost => "e by the system, the last is lost and another joins",
            Then::LostThenPicks => "e, the last is lost and another joins and he picks the desk",
            Then::SystemThenPicks => {
                "e by the system, the last is lost and another joins and he picks the desk"
            }
            Then::LinuxThenLost => {
                "e by Linux as the speakers are back, the last is lost and another joins"
            }
            Then::DeskThenOn => "a, the desk off, his own On",
            Then::DeskThenJoins => "c, the desk off, another joins",
            Then::LostAlone => "the last is lost and none joins",
            Then::LetGoAlone => "the last is let go and none goes on",
            Then::TwoOffThenOn => "two off, his own On",
            Then::TwoOffThenStart => "two off, his own Start",
            Then::TwoOffThenOnThenStop => "two off, his own On and at once his Stop",
            Then::LostThenStop => "the last is lost and he stops",
            Then::LetGoThenOnThenStop => {
                "the last is let go and another goes on and at once his Stop"
            }
        }
    }

    /// What is on besides the speaker whose fade runs, which plays there or is held by another app.
    fn on(self) -> (&'static str, Option<&'static str>) {
        match self {
            Then::HisOn | Then::HisStart | Then::Joins => (HEADSET, None),
            Then::SourceAndBack | Then::SourceAndBackLater => (SPEAKERS, Some(HEADSET)),
            Then::LostThenJoins
            | Then::LostThenJoinsLater
            | Then::SilentIsBack
            | Then::SilentWasHis
            | Then::SystemThenLost
            | Then::LostThenPicks
            | Then::SystemThenPicks
            | Then::LinuxThenLost
            | Then::LostThenStop
            | Then::LostAlone => (DESK, Some(SPEAKERS)),
            Then::LetGoThenOn
            | Then::LetGoAlone
            | Then::TwoOffThenOn
            | Then::TwoOffThenStart
            | Then::TwoOffThenOnThenStop
            | Then::LetGoThenOnThenStop => (DESK, Some("den")),
            Then::DeskThenOn | Then::DeskThenJoins => (DESK, None),
        }
    }

    /// His move ends the copy whose fade the row is of.
    fn ends_the_copy(self) -> bool {
        matches!(self, Then::HisOn | Then::HisStart | Then::Joins)
    }

    fn two_off(self) -> bool {
        matches!(
            self,
            Then::TwoOffThenOn | Then::TwoOffThenStart | Then::TwoOffThenOnThenStop
        )
    }

    fn lets_go(self) -> bool {
        matches!(
            self,
            Then::LetGoThenOn | Then::LetGoAlone | Then::LetGoThenOnThenStop
        )
    }

    fn by_the_system(self) -> bool {
        matches!(self, Then::SystemThenLost | Then::SystemThenPicks)
    }

    /// The pick's age rows: his or the system's, with both ways out.
    fn aged(self) -> bool {
        self.by_the_system() || matches!(self, Then::LostThenPicks | Then::LinuxThenLost)
    }
}

/// A pick of each age before the last speaker is lost, by him and by the system, left by the Stop and by another pick.
#[test]
fn clock_a_default_of_each_age() {
    let rows = [
        Then::LostThenJoins,
        Then::LetGoThenOn,
        Then::SystemThenLost,
        Then::LostThenPicks,
        Then::SystemThenPicks,
    ];
    let (mut failed, mut promised) = (0, 0);
    for row in rows {
        for linux in [false, true] {
            for picked in [50, 300, 2500, 3500, 10_000] {
                for fade in [20, 200, 500] {
                    for phase in [100, 400] {
                        let gap = if fade == 20 { 10 } else { 100 };
                        let scene = std::panic::AssertUnwindSafe(|| {
                            follows(row, false, linux, (fade, picked, phase, gap));
                        });
                        promised += 1;
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    // 0.9.4 sees a drop of 600 ms, so its rows of that drop stand beside ours of 100 ms.
    let (rows, broken) = linux_moves_it(&[100, 600]);
    (promised, failed) = (promised + rows, failed + broken);
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// The rows in which Linux moves the default as the speakers are back after each of these ms: promised, and broken off.
fn linux_moves_it(times: &[u64]) -> (u32, u32) {
    let (mut failed, mut promised) = (0, 0);
    for &gone in times {
        GONE_FOR.set(gone);
        for picked in [50, 300, 2500, 3500, 10_000] {
            for fade in [20, 200, 500] {
                for phase in [100, 400] {
                    let gap = if fade == 20 { 10 } else { 100 };
                    let row = Then::LinuxThenLost;
                    if (picked, phase) == (50, 100) {
                        left_out(
                            row.said(),
                            "50 ms after his On the desk has no copy yet to fade",
                        );
                        continue;
                    }
                    if gone > 100 && picked <= 300 && phase == 400 {
                        left_out(
                            row.said(),
                            "gone for 600 ms or longer and an On 50 or 300 ms before, 0.9.4 has no fade at the Off",
                        );
                        continue;
                    }
                    let times = (fade, picked, phase, gap);
                    let scene = std::panic::AssertUnwindSafe(|| follows(row, false, true, times));
                    promised += 1;
                    failed += u32::from(std::panic::catch_unwind(scene).is_err());
                }
            }
        }
    }
    GONE_FOR.set(100);
    (promised, failed)
}

/// The default Linux moves as the speakers come back, with them gone for longer than 0.9.4 takes to look.
#[test]
fn clock_linux_moves_it_as_the_speakers_are_gone_for_longer() {
    let (promised, failed) = linux_moves_it(&[100, 600, 1000]);
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// The only speaker on drops and returns three times, as long gone as back.
fn drops_three_times(linux: bool, gone: u64, fade: u64, phase: u64) {
    let mut kind = format!(
        "the speakers drop and return three times, the whole system, moved by nobody, \
         {phase} ms after a look, fade {fade}, gap 0"
    );
    if gone != 100 {
        kind = format!("{kind}, the speakers gone for {gone} ms");
    }
    LOGGED.set(true);
    let mut clock = only_on_from(&kind, linux, SPEAKERS, !linux);
    clock.fade = fade;
    clock.after_a_look(phase);
    let off = clock.ms;
    let began = clock.switch();
    CHOSEN.take();
    clock.change("the first drop");
    let mut hears = Hears::default();
    for drop in 1..=3 {
        let dropped = clock.speakers_drop(drop);
        clock.note();
        hears.pass(&mut clock, gone);
        clock.speakers_return(drop, dropped);
        hears.pass(&mut clock, gone);
    }
    let fades = vec![format!(
        "in the drops, a default configured before the stream {}, the default moved by [{}]",
        !linux,
        CHOSEN.take().join(" then ")
    )];
    hears.pass(&mut clock, 6000);
    way_out(clock, &hears, fades, &began, off, false, false);
}

/// Three short drops, and three long enough for 0.9.4 to see each and each return.
#[test]
fn clock_the_speakers_drop_and_return_three_times() {
    let (mut failed, mut promised) = (0, 0);
    for linux in [false, true] {
        for gone in [100, 600] {
            for fade in [20, 200, 500] {
                for phase in [100, 400] {
                    let scene = std::panic::AssertUnwindSafe(|| {
                        drops_three_times(linux, gone, fade, phase);
                    });
                    promised += 1;
                    failed += u32::from(std::panic::catch_unwind(scene).is_err());
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// Another app holds the speakers he switches on and lets go in steps of a poll over a whole wait, and after 1, 3 and 10 s.
#[test]
fn clock_retries_until_another_app_lets_go() {
    let (mut failed, mut promised) = (0, 0);
    for linux in [false, true] {
        for phase in [100, 400] {
            for held in [
                1000, 3000, 10_000, 12_000, 12_500, 13_000, 13_500, 14_000, 14_500, 15_000,
            ] {
                let scene = std::panic::AssertUnwindSafe(|| lets_go_after(linux, phase, held));
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

fn lets_go_after(linux: bool, phase: u64, held: u64) {
    QUIET.set(true);
    let kind =
        format!("he switches on held speakers {phase} ms after a look, let go after {held} ms");
    let mut clock = Clock::new(&kind, linux, 0.6, true, false);
    let audio = clock.scene.app().audio_mut();
    audio.fail_output(SPEAKERS, Some(BackendError::DeviceBusy));
    clock.pass(3000);
    clock.after_a_look(phase);
    clock.change("the On");
    clock.tries.clear();
    clock.scene.act(Act::On(SPEAKERS));
    clock.note();
    let mut holds: Vec<(u64, String)> = Vec::new();
    let mut step = |clock: &mut Clock| {
        let held_out = clock.scene.app().audio_mut().held_out();
        let named = held_out.first().map_or("none", String::as_str);
        let named = named.rsplit('.').next().unwrap_or(named).to_owned();
        if holds.last().is_none_or(|(_, was)| *was != named) {
            holds.push((clock.ms - clock.from, named));
        }
        clock.pass(10);
    };
    for _ in 0..held / 10 {
        step(&mut clock);
    }
    let quiet = clock.scene.app().audio_mut().playing_ids().is_empty();
    clock.premise(quiet, "the held speakers play");
    clock.scene.app().audio_mut().fail_output(SPEAKERS, None);
    let mut back = None;
    for _ in 0..500 {
        step(&mut clock);
        let playing = clock.scene.app().audio_mut().playing_ids();
        if back.is_none() && playing.iter().any(|id| id == SPEAKERS) {
            back = Some(clock.ms - clock.from - held);
        }
    }
    let tries: Vec<u64> = clock.tries.iter().map(|at| at - clock.from).collect();
    clock.premise(!tries.is_empty(), "no try is seen");
    let audio = clock.scene.app().audio_mut();
    let gain = audio
        .playing_params(SPEAKERS)
        .map_or(0.0, |params| params.gain);
    let sound = level(clock.scene.app(), SPEAKERS) * gain;
    println!(
        "RETRY {} {} | tried at {tries:?} ms | kept off {holds:?} | back after {} ms | plays at {sound:.4}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        back.map_or("no".to_owned(), |ms| ms.to_string()),
    );
    clock.scene.act(Act::Stop);
}

#[test]
fn clock_what_follows_his_pick_in_a_fade() {
    follows_all(
        false,
        &[
            Then::HisOn,
            Then::HisStart,
            Then::SourceAndBack,
            Then::LostThenJoins,
            Then::LetGoThenOn,
            Then::SilentIsBack,
            Then::SilentWasHis,
        ],
    );
}

#[test]
fn clock_what_follows_his_move_of_one_app_in_a_fade() {
    follows_all(
        true,
        &[
            Then::HisOn,
            Then::HisStart,
            Then::Joins,
            Then::SourceAndBack,
            Then::LostThenJoins,
            Then::LetGoThenOn,
        ],
    );
}

#[test]
fn clock_what_follows_with_no_fade() {
    for app in [false, true] {
        follows_all(app, &[Then::SourceAndBackLater, Then::LostThenJoinsLater]);
    }
}

/// The app's look at the one app's output in the fade, just before it and not due, for a move of each age.
#[test]
fn clock_one_app_of_each_age() {
    let mut rows = Vec::new();
    for row in [
        Then::HisOn,
        Then::HisStart,
        Then::Joins,
        Then::DeskThenOn,
        Then::DeskThenJoins,
        Then::SourceAndBack,
        Then::LostThenJoins,
        Then::LetGoThenOn,
    ] {
        for linux in [false, true] {
            for picked in [50, 300, 2500, 3500, 10_000] {
                rows.push((row, linux, picked, Moved::Both));
            }
        }
    }
    each_app_look(&rows);
}

/// He moves one role of the app and not the other, or also an app that was in a call; no app is moved on Linux.
#[test]
fn clock_one_role_or_a_call_moved() {
    let mut rows = Vec::new();
    for row in [
        Then::HisOn,
        Then::DeskThenOn,
        Then::LostThenJoins,
        Then::LetGoThenOn,
    ] {
        for moved in [
            Moved::OneRole(Role::Console),
            Moved::OneRole(Role::Multimedia),
            Moved::AndTheCall,
        ] {
            for picked in [50, 300, 3500, 10_000] {
                rows.push((row, false, picked, moved));
            }
        }
    }
    // No speaker joins, so these part by the wait alone.
    for picked in [50, 300, 3500, 10_000] {
        rows.push((
            Then::LostAlone,
            false,
            picked,
            Moved::OneRole(Role::Multimedia),
        ));
    }
    each_app_look(&rows);
}

/// A call's app that AudioSync had put on an output, and he moves it there himself, or to a third, before his Stop.
#[test]
fn clock_he_moves_the_call_back_before_his_stop() {
    let (mut failed, mut promised) = (0, 0);
    for (pinned, other) in [(SPEAKERS, HEADSET), (HEADSET, SPEAKERS)] {
        for first in [None, Some(other)] {
            for then in [Some(pinned), Some(DESK), None] {
                CALL_PLAN.set(Some(CallPlan {
                    pinned,
                    first,
                    then,
                }));
                for row in [Then::HisOn, Then::DeskThenOn] {
                    for (fade, gap) in [(200, 100), (500, 300)] {
                        for look in [AppLook::InTheFade, AppLook::JustBefore, AppLook::NotDue] {
                            for picked in [50, 3500] {
                                let times = (fade, picked, look.phase(fade), gap);
                                let scene = std::panic::AssertUnwindSafe(|| {
                                    let moved = Moved::AndTheCall;
                                    follows_of(row, true, false, times, moved, Some(look));
                                });
                                promised += 1;
                                failed += u32::from(std::panic::catch_unwind(scene).is_err());
                            }
                        }
                    }
                }
            }
        }
    }
    CALL_PLAN.set(None);
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// He switches a speaker on as the last ones fade, and from then on the system refuses to move a role.
#[test]
fn clock_a_role_refused_as_the_last_ones_fade() {
    let (mut failed, mut promised) = (0, 0);
    let rows = [
        Then::HisOn,
        Then::DeskThenOn,
        Then::TwoOffThenOn,
        Then::LetGoThenOn,
    ];
    for row in rows {
        for (linux, role) in [
            (false, Role::Console),
            (false, Role::Multimedia),
            (true, Role::Console),
        ] {
            for (fade, phase, gap) in [
                (200, 400, 50),
                (500, 400, 50),
                (500, 400, 300),
                (500, 100, 200),
            ] {
                WILL_REFUSE.set(Some(role));
                let scene = std::panic::AssertUnwindSafe(|| {
                    follows_of(
                        row,
                        false,
                        linux,
                        (fade, 10_000, phase, gap),
                        Moved::Nothing,
                        None,
                    );
                });
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
                WILL_REFUSE.set(None);
                REFUSED.set(None);
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// What comes while the system refuses to give the output back.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Refusal {
    StopThenEnds(u64),
    StreamsThenEnds(u64),
    StartThenStop { ends_first: bool },
    HePicks,
    TheSystemMoves,
    HeMovesTheOtherRole,
    ForGoodThenHePicks,
    ForAMinute,
    NothingFades,
}

impl Refusal {
    fn said(self) -> String {
        match self {
            Refusal::StopThenEnds(ms) => format!("his Stop and it ends after {ms} ms"),
            Refusal::StreamsThenEnds(ms) => {
                format!("his On and it ends after {ms} ms of the stream and then his Stop")
            }
            Refusal::StartThenStop { ends_first: true } => {
                "his Stop and his On and it ends before his next Stop".to_owned()
            }
            Refusal::StartThenStop { .. } => {
                "his Stop and his On and it ends after his next Stop".to_owned()
            }
            Refusal::HePicks => "his Stop and he picks the headset before it ends".to_owned(),
            Refusal::TheSystemMoves => {
                "his Stop and the system moves it to the desk before it ends".to_owned()
            }
            Refusal::HeMovesTheOtherRole => {
                "his Stop and he moves the other role to the headset before it ends".to_owned()
            }
            Refusal::ForGoodThenHePicks => {
                "his Stop and it never ends and he picks the headset".to_owned()
            }
            Refusal::ForAMinute => "his Stop and it never ends for a minute".to_owned(),
            Refusal::NothingFades => {
                "only the network speaker played and his Stop and it ends after 1000 ms".to_owned()
            }
        }
    }
}

/// The lines the app logged about the default output.
fn told_lines(log: &DebugLog, dir: &Path) -> usize {
    assert!(log.flush(Duration::from_secs(10)), "the log is written");
    let lines = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap_or_default();
    let told = lines
        .lines()
        .filter(|line| line.contains("default output:"));
    told.count()
}

fn a_refusal(what: Refusal, linux: bool, role: Role, gap: u64) {
    QUIET.set(true);
    let kind = format!(
        "refusal, {}, fade 500, gap {gap}, the {role:?} role",
        what.said()
    );
    let mut clock = Clock::new(&kind, linux, 0.6, true, false);
    let dir = test_dir(&format!("told-{}-{linux}", kind.replace([' ', ','], "-")));
    let log = DebugLog::new(Some(dir.join(FILE_NAME)));
    clock.scene.app().audio_mut().set_debug_log(log.clone());
    let den = clock.scene.den.clone();
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    clock.scene.configured.store(true, Ordering::Relaxed);
    clock.pass(1000);
    let fades = what != Refusal::NothingFades;
    if fades {
        clock.scene.act(Act::On(HEADSET));
    } else {
        clock.scene.act(Act::On("den"));
        clock.pass(500);
        clock.scene.sender.state(&den, SpeakerState::Playing);
    }
    clock.pass(5000);
    clock.fade = 500;
    clock.after_a_look(400);
    let there = clock.sounds_at();
    clock.premise(there == CABLE, "the sound isn't on the silent output");
    let off = clock.ms;
    let mut hears = Hears::default();
    if fades {
        clock.change("the Off");
        clock.scene.act(Act::Off(HEADSET));
        clock.note();
        hears.pass(&mut clock, gap);
    } else {
        clock.change("the Stop");
    }
    REFUSED.set(Some(role));
    let from = clock.ms - off;
    let mut until = None;
    let mut minute = String::new();
    if !matches!(what, Refusal::StreamsThenEnds(_)) {
        clock.scene.act(Act::Stop);
        clock.note();
    }
    let at_the_stop = clock.fades();
    let mut ends = |clock: &Clock| {
        REFUSED.set(None);
        until = Some(clock.ms - off);
    };
    let mut last_stop = clock.ms - off;
    match what {
        Refusal::StopThenEnds(ms) => {
            hears.pass(&mut clock, ms);
            ends(&clock);
        }
        Refusal::StreamsThenEnds(ms) => {
            clock.scene.act(Act::On(HEADSET));
            clock.note();
            hears.pass(&mut clock, ms);
            ends(&clock);
            hears.pass(&mut clock, 1000);
            clock.scene.act(Act::Stop);
            clock.note();
            last_stop = clock.ms - off;
        }
        Refusal::StartThenStop { ends_first } => {
            hears.pass(&mut clock, 1500);
            clock.scene.act(Act::On(HEADSET));
            clock.note();
            let audio = clock.scene.app().audio_mut();
            let streams = audio.session.is_some() || audio.next_start.is_some();
            clock.premise(streams, "his On starts no stream");
            hears.pass(&mut clock, 1000);
            if ends_first {
                ends(&clock);
                hears.pass(&mut clock, 600);
            }
            clock.scene.act(Act::Stop);
            clock.note();
            last_stop = clock.ms - off;
            if !ends_first {
                hears.pass(&mut clock, 1000);
                ends(&clock);
            }
        }
        Refusal::HePicks
        | Refusal::TheSystemMoves
        | Refusal::HeMovesTheOtherRole
        | Refusal::ForGoodThenHePicks => {
            let good = what == Refusal::ForGoodThenHePicks;
            hears.pass(&mut clock, if good { 10_000 } else { 1500 });
            if what == Refusal::TheSystemMoves {
                clock.default_to(DESK, "the system moves it to the desk");
            } else if what == Refusal::HeMovesTheOtherRole {
                let mut fake = clock.scene.fake.0.borrow_mut();
                let headset = Some(HEADSET.to_owned());
                match role {
                    Role::Console => fake.multimedia = headset,
                    Role::Multimedia => fake.console = headset,
                }
                drop(fake);
                clock.note();
            } else {
                clock.pick_default();
            }
            hears.pass(&mut clock, 1000);
            if !good {
                ends(&clock);
            }
        }
        Refusal::ForAMinute => {
            hears.pass(&mut clock, 2000);
            let volumes = clock.scene.app().audio_mut().volume_record();
            let before = (volumes.reads().len(), volumes.writes().len());
            let lines = told_lines(&log, &dir);
            WRITTEN.set([0; 4]);
            TRIES.set(0);
            hears.pass(&mut clock, 60_000);
            minute = format!(
                "; in a minute {} tries, {} lines, {} saves, {} levels set, {} levels read",
                TRIES.get(),
                told_lines(&log, &dir) - lines,
                WRITTEN.get()[2],
                volumes.writes().len() - before.1,
                volumes.reads().len() - before.0,
            );
        }
        Refusal::NothingFades => {
            hears.pass(&mut clock, 1000);
            ends(&clock);
        }
    }
    hears.pass(&mut clock, 3000);
    let asks = match (what, role) {
        (Refusal::HePicks | Refusal::ForGoodThenHePicks, _) => "headset and headset",
        (Refusal::TheSystemMoves, _) => "desk and desk",
        (Refusal::HeMovesTheOtherRole, Role::Console) => "speakers and headset",
        (Refusal::HeMovesTheOtherRole, Role::Multimedia) => "headset and speakers",
        (Refusal::ForAMinute, _) if linux => "cable and cable",
        (Refusal::ForAMinute, Role::Console) => "cable and speakers",
        (Refusal::ForAMinute, Role::Multimedia) => "speakers and cable",
        _ => "speakers and speakers",
    };
    let (heard, sounds) = Hears::now(&mut clock);
    let ends = clock.where_it_is();
    println!(
        "REFUSAL {} {} | refused from {from} ms to {}, the last Stop at {last_stop} ms, asks \
         {asks}, {} lines in all{minute}; at the first Stop {at_the_stop}; given back [{}] | {} | \
         {} | ends at {heard:.4} {sounds}, {ends}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        until.map_or("the end".to_owned(), |ms| format!("{ms} ms")),
        told_lines(&log, &dir),
        GIVEN_BACK.with_borrow(|given| told_after(given, off)),
        hears.spans(),
        hears.own_sound(),
    );
    clock.end();
}

/// The system refuses to give the output back for a while or for good.
#[test]
fn clock_a_refusal_and_what_comes_of_it() {
    let (mut failed, mut promised) = (0, 0);
    for what in [
        Refusal::StopThenEnds(1000),
        Refusal::StopThenEnds(5000),
        Refusal::StreamsThenEnds(1000),
        Refusal::StreamsThenEnds(5000),
        Refusal::StartThenStop { ends_first: true },
        Refusal::StartThenStop { ends_first: false },
        Refusal::HePicks,
        Refusal::TheSystemMoves,
        Refusal::HeMovesTheOtherRole,
        Refusal::ForGoodThenHePicks,
        Refusal::ForAMinute,
        Refusal::NothingFades,
    ] {
        for (linux, role) in [
            (false, Role::Console),
            (false, Role::Multimedia),
            (true, Role::Console),
        ] {
            // Linux has one default for both roles.
            if linux && what == Refusal::HeMovesTheOtherRole {
                continue;
            }
            // 0.9.4 gives it back between these two.
            for gap in [50, 300] {
                if what == Refusal::NothingFades && gap == 300 {
                    continue;
                }
                let scene = std::panic::AssertUnwindSafe(|| a_refusal(what, linux, role, gap));
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
                REFUSED.set(None);
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// A call runs and he stops: with nothing fading, the network speaker alone, or the headset's own fade.
fn a_call_at_a_stop(fade: Option<u64>, den_only: bool, phase: u64) {
    QUIET.set(true);
    let how = match (den_only, fade) {
        (true, _) => "only the network speaker on".to_owned(),
        (_, None) => "the headset on and nothing fading".to_owned(),
        (_, Some(ms)) => format!("the headset on, fade {ms}"),
    };
    let name = format!("a call runs and his Stop, {how}, {phase} ms after a look");
    let mut clock = Clock::new(&name, false, 0.6, true, false);
    let den = clock.scene.den.clone();
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    clock.scene.configured.store(true, Ordering::Relaxed);
    clock.pass(1000);
    if den_only {
        clock.scene.act(Act::On("den"));
        clock.pass(500);
        clock.scene.sender.state(&den, SpeakerState::Playing);
    } else {
        clock.scene.act(Act::On(HEADSET));
    }
    clock.pass(5000);
    let there = clock.sounds_at();
    clock.premise(there == CABLE, "the sound isn't on the silent output");
    let audio = clock.scene.app().audio_mut();
    audio.add_app(CALLER, "call.exe");
    audio.listen(CALLER, true);
    audio.open_session(CALLER, CABLE);
    Backend::follow_new_sessions(clock.scene.app());
    clock.scene.hold_clock();
    clock.pass(1000);
    let pinned = clock.calls_kept();
    clock.premise(pinned == 1, "the call isn't left on the speakers");
    let audio = clock.scene.app().audio_mut();
    audio.move_session(CALLER, CABLE, SPEAKERS);
    clock.pass(3000);
    clock.fade = fade.unwrap_or(20);
    clock.after_a_look(phase);
    let before = clock.where_it_is();
    clock.change("Stop");
    let nothing_fades = fade.is_none() && !den_only;
    if nothing_fades {
        clock.scene.app().audio_mut().driver().hold_fades(false);
    }
    clock.scene.act(Act::Stop);
    clock.note();
    let fades = clock.fades();
    let none = clock.scene.app().audio_mut().retiring.is_empty();
    clock.premise(!nothing_fades || none, "an output fades");
    let at_the_stop = clock.where_it_is();
    let mut hears = Hears::default();
    hears.pass(&mut clock, 5000);
    let (heard, sounds) = Hears::now(&mut clock);
    let ends = clock.where_it_is();
    println!(
        "CALLS {} {} | at the Stop {fades} | before it {before}; at it {at_the_stop} | {} | {} | \
         ends at {heard:.4} {sounds}, {ends}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        hears.spans(),
        hears.own_sound(),
    );
    clock.end();
}

/// The one app is still to be put back at every look of a fade, twice over.
fn an_app_in_a_fade(fade: u64, phase: u64) {
    QUIET.set(true);
    let name =
        format!("the one app, his Off and Stop, twice, fade {fade}, {phase} ms after a look");
    let mut clock = Clock::new(&name, false, 0.6, true, true);
    clock.scene.configured.store(true, Ordering::Relaxed);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    clock.one_app = true;
    clock.app_plays();
    let mut hears = Hears::default();
    let (mut noted, mut once, mut settings) = (0, true, Vec::new());
    for round in 0..2 {
        clock.fade = 20;
        clock.scene.act(Act::On(SPEAKERS));
        let audio = clock.scene.app().audio_mut();
        if audio.session.is_none() && audio.next_start.is_none() {
            clock.scene.act(Act::Start);
        }
        // The bins run on from the first Off, so nothing after it passes unheard.
        let mut on = |clock: &mut Clock, ms: u64| match round {
            0 => clock.pass(ms),
            _ => hears.pass(clock, ms),
        };
        on(&mut clock, 5000);
        clock.copy_is_on(&[SPEAKERS]);
        let moved = clock.app_setting();
        clock.premise(moved == "cable", "the app isn't moved");
        clock.fade = fade;
        let look = clock.look + phase - clock.ms;
        on(&mut clock, look);
        if round == 0 {
            clock.change("the first Off");
        }
        clock.scene.act(Act::Off(SPEAKERS));
        clock.app_plays();
        clock.note();
        hears.pass(&mut clock, 10);
        clock.scene.act(Act::Stop);
        clock.app_plays();
        clock.note();
        for _ in 0..300 {
            hears.pass(&mut clock, 10);
            // The same name noted more than once is still one app.
            let kept = format!("{:?}", clock.scene.app().audio_mut().app_redirect);
            let taken = kept.split("taken_over: [").nth(1).unwrap_or_default();
            let taken = taken.split(']').next().unwrap_or_default();
            let names: Vec<&str> = taken.split(", ").filter(|one| !one.is_empty()).collect();
            noted = noted.max(names.len());
            once &= names.iter().all(|one| *one == "\"player.exe\"");
        }
        let kept = clock
            .scene
            .app()
            .audio_mut()
            .app_redirect
            .record()
            .is_some();
        settings.push(format!(
            "moved to {moved}, then {}, recorded {kept}",
            clock.app_setting()
        ));
    }
    let (heard, sounds) = Hears::now(&mut clock);
    let ends = clock.where_it_is();
    println!(
        "CALLS {} {} | noted {noted} times at most, kept as noted once {once} | [{}] | {} | {} | \
         ends at {heard:.4} {sounds}, {ends}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        settings.join(" / "),
        hears.spans(),
        hears.own_sound(),
    );
    clock.end();
}

/// 0.9.4's fakes point no stream on Linux, so these are Windows rows.
#[test]
fn clock_a_call_at_a_stop_and_an_app_in_a_long_fade() {
    let (mut failed, mut promised) = (0, 0);
    for phase in [100, 400] {
        for (fade, den_only) in [(None, false), (None, true), (Some(500), false)] {
            let scene = std::panic::AssertUnwindSafe(|| a_call_at_a_stop(fade, den_only, phase));
            promised += 1;
            failed += u32::from(std::panic::catch_unwind(scene).is_err());
        }
        for fade in [20, 500] {
            let scene = std::panic::AssertUnwindSafe(|| an_app_in_a_fade(fade, phase));
            promised += 1;
            failed += u32::from(std::panic::catch_unwind(scene).is_err());
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// He moves nothing: how long the one app stays silent once its last speaker is gone and the stream runs on.
#[test]
fn clock_one_app_put_back() {
    each_app_look(&[
        (Then::LostAlone, false, 50, Moved::Nothing),
        (Then::LetGoAlone, false, 50, Moved::Nothing),
    ]);
}

fn each_app_look(rows: &[(Then, bool, u64, Moved)]) {
    let (mut failed, mut promised) = (0, 0);
    for &(row, linux, picked, moved) in rows {
        for (fade, gap) in [(20, 10), (200, 100), (500, 300)] {
            // Both changes of the source come inside the fade.
            let source = row == Then::SourceAndBack;
            if source && fade == 20 {
                continue;
            }
            let gap = if source { gap / 2 } else { gap };
            // The headset's own copy, which ends at the move, still fades at the Off.
            if row.ends_the_copy() && picked > fade && picked < 3500 {
                continue;
            }
            for look in [AppLook::InTheFade, AppLook::JustBefore, AppLook::NotDue] {
                let ended = look == AppLook::InTheFade && moved != Moved::OneRole(Role::Multimedia);
                if ended && row.ends_the_copy() && (fade, picked) == (500, 300) && gap >= 300 {
                    left_out(row.said(), FADED_BEFORE);
                    continue;
                }
                let times = (fade, picked, look.phase(fade), gap);
                let scene = std::panic::AssertUnwindSafe(|| {
                    follows_of(row, true, linux, times, moved, Some(look));
                });
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// How many rows a test promised and how many were played to their end.
/// The rows of a scene, each by itself: one that breaks off leaves the rest to play.
#[derive(Default)]
struct Rows {
    promised: u32,
    failed: u32,
}

impl Rows {
    fn play(&mut self, row: impl FnOnce()) {
        self.promised += 1;
        let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(row));
        self.failed += u32::from(played.is_err());
    }

    fn all_played(self) {
        tell_rows(self.promised, self.failed);
        assert_eq!(self.failed, 0, "scenes that broke off");
    }
}

fn tell_rows(promised: u32, failed: u32) {
    if setting_takes() > 0 {
        println!(
            "SLOW {}: each output set takes {} ms, a value chosen for the test, not measured on a PC",
            env!("CARGO_PKG_VERSION"),
            setting_takes()
        );
    }
    println!(
        "ROWS {} promised {promised}, played {}",
        env!("CARGO_PKG_VERSION"),
        promised - failed
    );
}

/// A row no setup can give its premise is not promised, and says why.
fn left_out(row: &str, why: &str) {
    let version = env!("CARGO_PKG_VERSION");
    println!("LEFT OUT {version} {row}: {why}");
}

const FADED_BEFORE: &str = "a 500 ms fade that began at his pick 300 ms before the Off is over";

fn follows_all(app: bool, rows: &[Then]) {
    let (mut failed, mut promised) = (0, 0);
    // 0.9.4 looks at the default every 3 s, so it has read a move of 3500 ms before.
    let times: [(u64, u64, &[u64]); 4] = [
        (200, 50, &[0, 50, 100]),
        (500, 50, &[0, 50, 100, 300]),
        (500, 300, &[0, 50, 100]),
        (500, 3500, &[0, 100]),
    ];
    for &row in rows {
        for linux in [false, true] {
            for (fade, picked, gaps) in times {
                for &gap in gaps {
                    let source = matches!(row, Then::SourceAndBack | Then::SourceAndBackLater);
                    // Both changes of the source come inside the fade.
                    if source && (gap == 0 || 2 * gap >= fade) {
                        continue;
                    }
                    // The headset's own copy, which ends at the move, still fades at the Off, or he moves it later.
                    let silent = matches!(row, Then::SilentIsBack | Then::SilentWasHis);
                    if silent && picked > fade
                        || row.ends_the_copy() && picked > fade && picked < 3500
                    {
                        continue;
                    }
                    for phase in [100, 400] {
                        let scene = std::panic::AssertUnwindSafe(|| {
                            follows(row, app, linux, (fade, picked, phase, gap));
                        });
                        promised += 1;
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    // Acts that come once 0.9.4 has read the change as well.
    let mut long_after = Vec::new();
    for &row in rows {
        if matches!(row, Then::SilentIsBack | Then::SilentWasHis) {
            for linux in [false, true] {
                for phase in [100, 400] {
                    long_after.push((row, linux, (500, 50, phase, 3500)));
                }
            }
        }
        if row == Then::SourceAndBack && !app {
            for fade in [200, 500] {
                for picked in [3500, 10_000] {
                    // One look falls between the change and the change back.
                    long_after.push((row, false, (fade, picked, 400, 50)));
                }
            }
        }
    }
    let paired_gaps: [(u64, &[u64]); 2] = [(200, &[0, 50, 100]), (500, &[0, 50, 100, 300])];
    // Each row of a young pick beside the same one with a pick 3.5 s and 10 s old.
    for &row in rows {
        let paired = !matches!(row, Then::SilentIsBack | Then::SilentWasHis);
        if !paired || app && row != Then::LostThenJoinsLater {
            continue;
        }
        for linux in [false, true] {
            for (fade, gaps) in paired_gaps {
                for (&gap, picked) in gaps.iter().flat_map(|gap| [(gap, 3500), (gap, 10_000)]) {
                    for phase in [100, 400] {
                        let played = picked == 3500 && fade == 500 && [0, 100].contains(&gap)
                            || long_after.contains(&(row, linux, (fade, picked, phase, gap)));
                        let source = matches!(row, Then::SourceAndBack | Then::SourceAndBackLater);
                        if !played && !(source && (gap == 0 || 2 * gap >= fade)) {
                            long_after.push((row, linux, (fade, picked, phase, gap)));
                        }
                    }
                }
            }
        }
    }
    for (row, linux, times) in long_after {
        let scene = std::panic::AssertUnwindSafe(|| follows(row, app, linux, times));
        promised += 1;
        failed += u32::from(std::panic::catch_unwind(scene).is_err());
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

fn follows(row: Then, app: bool, linux: bool, times: (u64, u64, u64, u64)) {
    follows_of(row, app, linux, times, Moved::Both, None);
}

fn follows_of(
    row: Then,
    app: bool,
    linux: bool,
    (fade, picked, phase, gap): (u64, u64, u64, u64),
    moved: Moved,
    app_look: Option<AppLook>,
) {
    QUIET.set(true);
    let what = match moved {
        _ if !app => "the whole system".to_owned(),
        Moved::OneRole(role) => format!("one app by its {role:?} role"),
        Moved::AndTheCall => match CALL_PLAN.get() {
            Some(CallPlan {
                pinned,
                first,
                then,
            }) => format!(
                "one app and a call put on {} then {} and after the On {}",
                short(pinned),
                first.map_or("left".to_owned(), short),
                then.map_or("left".to_owned(), short)
            ),
            None => "one app and one that was in a call".to_owned(),
        },
        _ => "one app".to_owned(),
    };
    let mut kind = format!(
        "{}, {what}, moved {}, {phase} ms after a look, fade {fade}, gap {gap}",
        row.said(),
        if moved == Moved::Nothing {
            "by nobody".to_owned()
        } else {
            format!("{picked} ms before")
        },
    );
    if let Some(look) = app_look {
        kind = format!("{kind}, {}", look.said());
    }
    let gone = GONE_FOR.get();
    if gone != 100 {
        kind = format!("{kind}, the speakers gone for {gone} ms");
    }
    if let Some(role) = WILL_REFUSE.get() {
        kind = format!("{kind}, the system refuses to move the {role:?} role");
    }
    LOGGED.set(row == Then::LinuxThenLost);
    let mut clock = Clock::new(&kind, linux, 0.6, true, app);
    clock.twin = gap >= 3500 || row.ends_the_copy() && picked >= 3500 && moved != Moved::Nothing;
    let den = clock.scene.den.clone();
    let silent = matches!(row, Then::SilentIsBack | Then::SilentWasHis);
    let lost = silent
        || row.aged()
        || matches!(
            row,
            Then::LostThenJoins | Then::LostThenJoinsLater | Then::LostAlone | Then::LostThenStop
        );
    let joins = lost || matches!(row, Then::Joins | Then::DeskThenJoins);
    let later = matches!(row, Then::SourceAndBackLater | Then::LostThenJoinsLater);
    if joins {
        clock.scene.sender.gone(&den);
        clock.pass(1000);
        clock.scene.act(Act::Auto("den"));
    }
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    let by_linux = row == Then::LinuxThenLost;
    clock.scene.configured.store(!by_linux, Ordering::Relaxed);
    let configured = clock.scene.configured.load(Ordering::Relaxed);
    if app {
        clock.one_app = true;
        // Linux moves no app, so this one starts where Windows' is moved to.
        clock.aimed = linux.then_some(CABLE);
        clock.app_plays();
    }
    match row {
        Then::SilentIsBack => {
            clock.default_to(HEADSET, "the headset was his default");
            clock.scene.act(Act::UnplugQuietly(CABLE));
            clock.follow = Some(clock.ms + 50);
        }
        Then::SilentWasHis => clock.default_to(CABLE, "the silent output was his default"),
        _ if row.by_the_system() => {
            clock.scene.act(Act::UnplugQuietly(HEADSET));
            clock.follow = Some(clock.ms + 50);
        }
        _ => {}
    }
    clock.pass(1000);
    let (first, second) = row.on();
    if !by_linux {
        clock.scene.act(Act::On(first));
    }
    if let Some(second) = second {
        clock.scene.act(Act::On(second));
    }
    if second == Some("den") {
        clock.pass(500);
        clock.scene.sender.state(&den, SpeakerState::Playing);
    }
    clock.pass(5000);
    clock.fade = fade;
    let (mut dropped, mut in_the_drop) = (None, None);
    if by_linux {
        clock.after_a_look((phase + 20_000 - gone - picked) % 500);
        CHOSEN.take();
        // The drop is told by its own clock, which ends at the Off.
        clock.from = clock.ms;
        dropped = Some(clock.speakers_drop(1));
        let mut heard = Hears::default();
        heard.pass(&mut clock, gone);
        in_the_drop = Some(heard);
    } else {
        clock.after_a_look((phase + 10_000 - picked) % 500);
    }
    let off = clock.ms + picked;
    if let Some(look) = app_look {
        clock.app_looks_at(off, look.after(fade));
    }
    if moved == Moved::AndTheCall {
        clock.moves_a_call();
    }
    if moved == Moved::Nothing {
        // The app plays on where AudioSync moved it.
    } else if app {
        if let Some(fake) = &clock.apps {
            let headset = crate::audio::app_output::render_interface(HEADSET);
            for role in [Role::Console, Role::Multimedia] {
                if !matches!(moved, Moved::OneRole(one) if one != role) {
                    fake.0.borrow_mut().put("player.exe", role, &headset);
                }
                let plan = CALL_PLAN.get();
                let to = plan.map_or(Some(HEADSET), |plan| plan.first);
                if let Some(to) = to.filter(|_| moved == Moved::AndTheCall) {
                    let to = crate::audio::app_output::render_interface(to);
                    fake.0.borrow_mut().put("call.exe", role, &to);
                }
            }
        } else {
            clock.aimed = Some(HEADSET);
        }
        clock.app_plays();
    } else if let Some(drop) = dropped {
        clock.speakers_return(1, drop);
        clock.scene.act(Act::On(DESK));
    } else if row.by_the_system() {
        // Linux keeps the output the app configured while it is there.
        clock.comes_back(HEADSET);
        if !linux {
            clock.default_to(
                HEADSET,
                "Windows moves it to the headset as it is plugged in",
            );
        }
    } else if !silent {
        clock.pick_default();
    }
    if let Some(look) = app_look.filter(|_| picked >= EVERY_LOOK && moved != Moved::Nothing) {
        // The app looks as he moves it and then every 3 s, so his move sets where the later looks fall.
        clock.pass(20);
        clock.app_looks_at(off, look.after(fade));
        clock.pass(picked - 20);
    } else if let Some(heard) = &mut in_the_drop {
        heard.pass(&mut clock, picked);
    } else {
        clock.pass(picked);
    }
    let wanted = match row {
        Then::SilentWasHis => CABLE,
        _ if row.by_the_system() && linux => CABLE,
        _ if matches!(moved, Moved::Nothing | Moved::OneRole(Role::Multimedia)) => CABLE,
        _ => HEADSET,
    };
    let there = clock.sounds_at();
    clock.premise(
        by_linux || there == wanted,
        "the sound isn't where he moved it",
    );
    clock.linux_moves_no_app();
    let playing = clock.scene.app().audio_mut().playing_ids().join(" ");
    let playing = playing.replace("{0.0.0.00000000}.", "");
    let mover = match (silent, row.by_the_system(), linux) {
        (true, ..) => "nobody yet",
        _ if moved == Moved::Nothing => "nobody",
        _ if by_linux => "Linux, as the speakers are back",
        (_, true, true) => {
            "nobody: the headset is plugged in, and Linux keeps the default the app configured"
        }
        (_, true, false) => "Windows, as the headset is plugged in",
        _ => "him",
    };
    let looked = clock.checked.last().map_or(0, |at| clock.ms - at);
    let switch = format!(
        "{}, moved by {mover}, the default looked at every {EVERY_LOOK} ms, last {looked} ms before",
        clock.switch()
    );
    clock.at_act("the Off");
    clock.change("the Off");
    clock.scene.act(Act::Off(first));
    if row.two_off() {
        clock.scene.act(Act::Off("den"));
    }
    clock.note();
    let mut hears = Hears::default();
    let mut fades = vec![clock.fading("at the Off", row)];
    if by_linux {
        fades.push(format!(
            "a default configured before the stream {configured}, the default moved by [{}]",
            CHOSEN.take().join(" then ")
        ));
    }
    if let Some(heard) = &in_the_drop {
        fades.push(format!(
            "in the drop heard [{}], {}",
            heard.spans().replace("; ", ", "),
            heard.own_sound()
        ));
    }
    if lost && !later {
        clock.scene.act(Act::UnplugQuietly(SPEAKERS));
        clock.follow = Some(clock.ms + 50);
    }
    match row {
        _ if row.lets_go() => {
            let audio = clock.scene.app().audio_mut();
            audio.apply_on_demand(vec![Action::Release(id_of(&den))]);
        }
        Then::SilentIsBack => clock.silent_is_back(),
        Then::SilentWasHis => clock.default_to(HEADSET, "he picks the headset"),
        _ => {}
    }
    clock.app_plays();
    if later {
        clock.pass(5000);
        clock.change("the fade is long over");
        if lost {
            clock.scene.act(Act::UnplugQuietly(SPEAKERS));
            clock.follow = Some(clock.ms + 50);
            clock.app_plays();
        }
    }
    hears.pass(&mut clock, gap);
    fades.push(clock.fading("at the next act", row));
    let runs = clock.scene.app().audio_mut().session.is_some();
    if WILL_REFUSE.get().is_some() {
        REFUSED.set(WILL_REFUSE.get());
        clock.refused = Some(clock.ms);
    }
    match row {
        Then::HisOn | Then::DeskThenOn => clock.scene.act(Act::On(HEADSET)),
        Then::LostAlone | Then::LetGoAlone => {}
        Then::HisStart | Then::TwoOffThenStart => clock.scene.act(Act::Start),
        Then::TwoOffThenOn => clock.scene.act(Act::On(HEADSET)),
        Then::TwoOffThenOnThenStop | Then::LetGoThenOnThenStop => {
            clock.scene.act(Act::On(HEADSET));
            clock.app_plays();
            hears.pass(&mut clock, 20);
            clock.scene.act(Act::Stop);
        }
        Then::LostThenStop => clock.scene.act(Act::Stop),
        Then::Joins
        | Then::DeskThenJoins
        | Then::LostThenJoins
        | Then::LostThenJoinsLater
        | Then::SilentIsBack
        | Then::SilentWasHis
        | Then::SystemThenLost
        | Then::LostThenPicks
        | Then::LinuxThenLost
        | Then::SystemThenPicks => {
            clock.scene.sender.appear(&den);
            hears.pass(&mut clock, 1000);
            clock.scene.sender.state(&den, SpeakerState::Playing);
        }
        Then::SourceAndBack | Then::SourceAndBackLater => {
            let (away, back) = if app {
                ("system", PLAYER_KEY)
            } else {
                (PLAYER_KEY, "system")
            };
            clock.source(away);
            clock.app_plays();
            hears.pass(&mut clock, gap);
            fades.push(clock.fading("at the way back", row));
            clock.source(back);
        }
        Then::LetGoThenOn => clock.scene.act(Act::On(SPEAKERS)),
    }
    let goes_on = lost || row.lets_go();
    clock.premise(runs || !goes_on, "the stream doesn't run on");
    clock.app_plays();
    clock.note();
    hears.pass(&mut clock, 6000);
    if let Some(plan) = CALL_PLAN.get() {
        clock.tell_the_call("6 s after the On");
        if let (Some(to), Some(fake)) = (plan.then, &clock.apps) {
            STEP.set("after he moves the call's app".to_owned());
            let to = crate::audio::app_output::render_interface(to);
            for role in [Role::Console, Role::Multimedia] {
                fake.0.borrow_mut().put("call.exe", role, &to);
            }
        }
        hears.pass(&mut clock, 1000);
        clock.tell_the_call("before the Stop");
    }
    way_out(
        clock,
        &hears,
        fades,
        &format!("copies on [{playing}], {switch}"),
        off,
        app && moved == Moved::Nothing,
        matches!(row, Then::LostThenPicks | Then::SystemThenPicks),
    );
}

/// What both versions hold as the row ends, then his Stop or his pick of the desk, and what is heard after it.
fn way_out(
    mut clock: Clock,
    hears: &Hears,
    mut fades: Vec<String>,
    began: &str,
    off: u64,
    put_back: bool,
    picks_the_desk: bool,
) {
    let (heard, sounds) = Hears::now(&mut clock);
    let ends = clock.where_it_is();
    fades.extend(clock.first_look.clone());
    fades.push(clock.app_look_times(off));
    fades.push(clock.told_since(off));
    fades.push(format!("the sound went [{}]", hears.moves.join(", ")));
    let faded = (clock.faded + 10).saturating_sub(clock.from);
    fades.push(format!("the last fade ended at {faded} ms"));
    if put_back {
        let back = clock.own_back.map_or("no".to_owned(), |ms| ms.to_string());
        fades.push(format!("the app's own sound back after {back} ms"));
    }
    fades.push(format!(
        "before the end the default moved by [{}]",
        CHOSEN.take().join(" then ")
    ));
    if picks_the_desk {
        clock.change("he picks the desk");
        clock.default_to(DESK, "he picks the desk");
    } else {
        clock.change("Stop");
        clock.scene.act(Act::Stop);
    }
    clock.app_plays();
    clock.note();
    let mut after = Hears::default();
    after.pass(&mut clock, 4000);
    let (last, lasts) = Hears::now(&mut clock);
    let last_ends = clock.where_it_is();
    if CALL_PLAN.get().is_some() {
        clock.tell_the_call("after the Stop");
        clock.call_told();
    }
    fades.push(format!(
        "at the end the default moved by [{}]",
        CHOSEN.take().join(" then ")
    ));
    let result = format!(
        "{} | {} | ends at {heard:.4} {sounds}, {ends} | {} | {} | ends at {last:.4} {lasts}, \
         {last_ends}",
        hears.spans(),
        hears.own_sound(),
        after.spans(),
        after.own_sound(),
    );
    if !played_before() {
        println!(
            "FOLLOW {} {} | {began}; {} | {result}",
            env!("CARGO_PKG_VERSION"),
            clock.name,
            fades.join("; "),
        );
        if let Some(refused) = clock.refused {
            println!(
                "REFUSED {} {} | given back [{}]; refused from {} ms on; {} at the end",
                env!("CARGO_PKG_VERSION"),
                clock.name,
                GIVEN_BACK.with_borrow(|given| told_after(given, off)),
                refused as i64 - off as i64,
                clock.ms as i64 - off as i64
            );
        }
        clock.end();
    }
    PLAYED.with_borrow_mut(|played| {
        if let Some(played) = played {
            played.push(result);
        }
    });
}

/// Nobody moves anything, or he did long before, and the next act comes while the output is not given back yet.
#[test]
fn clock_an_act_before_the_output_is_back() {
    let (mut failed, mut promised) = (0, 0);
    let rows = [
        Then::HisOn,
        Then::HisStart,
        Then::Joins,
        Then::DeskThenOn,
        Then::LostThenJoins,
        Then::LetGoThenOn,
        Then::SourceAndBack,
        Then::TwoOffThenOn,
        Then::TwoOffThenStart,
        Then::TwoOffThenOnThenStop,
        Then::LostThenStop,
        Then::LetGoThenOnThenStop,
    ];
    // The next poll comes 500 ms after the last look, so the act falls before it and after it.
    let times = [
        (200, 400, 50),
        (200, 400, 150),
        (500, 400, 50),
        (500, 400, 150),
        (500, 400, 300),
        (500, 100, 200),
        (500, 100, 450),
        (20, 400, 10),
        (20, 100, 10),
    ];
    for row in rows {
        for (app, linux) in [(false, false), (false, true), (true, false)] {
            for (moved, picked) in [
                (Moved::Nothing, 10_000),
                (Moved::Both, 300),
                (Moved::Both, 3500),
                (Moved::Both, 10_000),
            ] {
                for (fade, phase, gap) in times {
                    // Both changes of the source come inside the fade.
                    if row == Then::SourceAndBack && 2 * gap >= fade {
                        continue;
                    }
                    // The headset's own copy, which ends at the move, still fades at the Off.
                    if row.ends_the_copy() && picked == 300 && fade <= 200 {
                        continue;
                    }
                    if row.ends_the_copy() && picked == 300 && gap >= if app { 300 } else { 450 } {
                        left_out(row.said(), FADED_BEFORE);
                        continue;
                    }
                    // The app's look sets the phase, so these two are one row there.
                    if app && fade == 20 && phase == 100 {
                        continue;
                    }
                    let look = app.then_some(AppLook::InTheFade);
                    let phase = look.map_or(phase, |look| look.phase(fade));
                    let scene = std::panic::AssertUnwindSafe(|| {
                        follows_of(row, app, linux, (fade, picked, phase, gap), moved, look);
                    });
                    promised += 1;
                    failed += u32::from(std::panic::catch_unwind(scene).is_err());
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// Where a move falls inside a fade that outlives the stream's own.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Within {
    /// The source goes to an app, the default is moved, and the source goes back.
    TheAppsTurn,
    /// The last speaker is off, the default is moved, and another goes on.
    TheLastOff,
    /// The same, and his Stop 20 ms later.
    TheLastOffThenStop,
    /// The one app is moved after its look in the fade, and another speaker goes on.
    AfterTheAppsLook,
    /// The same, and the den connects by itself.
    AfterTheAppsLookJoins,
    /// The one app's source goes to the whole system, the app is moved, and the source goes back.
    TheSystemsTurn,
}

impl Within {
    fn said(self) -> &'static str {
        match self {
            Within::TheAppsTurn => "an older fade, the source to an app, a move, the source back",
            Within::TheLastOff => "an older fade, the last off, a move, another on",
            Within::TheLastOffThenStop => {
                "an older fade, the last off, a move, another on and at once his Stop"
            }
            Within::AfterTheAppsLook => "the app's look in the fade, a move, another on",
            Within::AfterTheAppsLookJoins => "the app's look in the fade, a move, another joins",
            Within::TheSystemsTurn => {
                "an older fade, the source to the whole system, a move, the source back"
            }
        }
    }

    fn app(self) -> bool {
        !matches!(self, Within::TheAppsTurn) && !self.last_off()
    }

    /// The speaker whose fade runs, and the last one with it.
    fn on(self) -> (&'static str, &'static str) {
        match self {
            // Another app holds the desk, so the stream it is on in has no fade of its own.
            Within::TheAppsTurn | Within::TheSystemsTurn => (SPEAKERS, DESK),
            Within::TheLastOff | Within::TheLastOffThenStop | Within::AfterTheAppsLook => {
                (DESK, "den")
            }
            Within::AfterTheAppsLookJoins => (DESK, SPEAKERS),
        }
    }

    fn last_off(self) -> bool {
        matches!(self, Within::TheLastOff | Within::TheLastOffThenStop)
    }

    fn there_and_back(self) -> bool {
        matches!(self, Within::TheAppsTurn | Within::TheSystemsTurn)
    }
}

/// He or the system moves the sound while a speaker's fade outlives the stream's own, and the next act comes inside it.
#[test]
fn clock_a_move_inside_an_older_fade() {
    let (mut failed, mut promised) = (0, 0);
    for row in [
        Within::TheAppsTurn,
        Within::TheLastOff,
        Within::TheLastOffThenStop,
        Within::AfterTheAppsLook,
        Within::AfterTheAppsLookJoins,
        Within::TheSystemsTurn,
    ] {
        for (linux, system) in [(false, false), (false, true), (true, false), (true, true)] {
            // Linux moves no app, and Windows keeps an app where he set it.
            if row.app() && (linux || system) {
                continue;
            }
            left_out(
                row.said(),
                "a 20 ms fade never outlives the stream's own, so no act comes in between",
            );
            for fade in [20, 200, 500] {
                // From the poll in the fade to the move, and from there to the next act.
                let short: &[(i64, u64)] = &[(0, 540)];
                let long: &[(i64, u64)] = &[(-20, 40), (10, 20), (30, 30), (30, 540)];
                for &(moves, next) in if fade == 20 { short } else { long } {
                    // Only the app's look is asked for before the move.
                    if row.app() && moves < 0 {
                        continue;
                    }
                    // The move inside the fade, and the same acts with a move 3.5 s and 10 s before them.
                    for before in [None, Some(3500), Some(10_000)] {
                        let scene = std::panic::AssertUnwindSafe(|| {
                            moves_within(row, (linux, system), fade, (moves, next), before, false);
                        });
                        promised += 1;
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// He moves the sound and changes the source twice inside an older fade, 20 times each: with an output set at once, and
/// with one that takes the system longer to set than an ended stream's own fade.
#[test]
fn clock_the_same_acts_twenty_times() {
    let (mut failed, mut promised) = (0, 0);
    for row in [Within::TheAppsTurn, Within::TheSystemsTurn] {
        for (linux, system) in [(false, false), (false, true), (true, false), (true, true)] {
            if row.app() && (linux || system) {
                continue;
            }
            for (moves, next) in [(10, 20), (-20, 40), (10, 60)] {
                if row.app() && moves < 0 {
                    continue;
                }
                for before in [None, Some(3500), Some(10_000)] {
                    for slow in [false, true] {
                        PLAYED.set(Some(Vec::new()));
                        for _ in 0..20 {
                            let scene = std::panic::AssertUnwindSafe(|| {
                                moves_within(
                                    row,
                                    (linux, system),
                                    200,
                                    (moves, next),
                                    before,
                                    slow,
                                );
                            });
                            let _ = std::panic::catch_unwind(scene);
                            SETTING_TAKES.set(0);
                        }
                        let played = PLAYED.take().unwrap_or_default();
                        let results: std::collections::BTreeSet<&String> = played.iter().collect();
                        promised += 1;
                        failed += u32::from(played.len() != 20);
                        println!(
                            "RESULTS {} {}, {}, {}, moved {before:?} ms before, acts at {moves} ms, gap \
                             {next}, set {}: {} plays, {} results",
                            env!("CARGO_PKG_VERSION"),
                            row.said(),
                            if linux { "Linux" } else { "Windows" },
                            if system { "by the system" } else { "by him" },
                            if slow { "slowly" } else { "at once" },
                            played.len(),
                            results.len()
                        );
                        if results.len() > 1 {
                            for result in results {
                                println!("RESULT {} {result}", env!("CARGO_PKG_VERSION"));
                            }
                        }
                    }
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

fn moves_within(
    row: Within,
    (linux, system): (bool, bool),
    fade: u64,
    (moves, next): (i64, u64),
    before: Option<u64>,
    slow: bool,
) {
    // From the first Off to the change of the source, and to the poll inside its fade, in ms.
    let (away_at, poll): (u64, u64) = if fade == 20 { (0, 10) } else { (40, 100) };
    QUIET.set(true);
    let app = row.app();
    let what = if app { "one app" } else { "the whole system" };
    let who = if system { "the system" } else { "him" };
    let when = before.map_or(format!("{moves} ms after the poll"), |ms| {
        format!("{ms} ms before")
    });
    let kind = format!(
        "{}, {what}, by {who}, moved {when}, acts at {moves} ms, fade {fade}, gap {next}{}",
        row.said(),
        if slow { ", an output set slowly" } else { "" }
    );
    let mut clock = Clock::new(&kind, linux, 0.6, true, app);
    let den = clock.scene.den.clone();
    if row == Within::AfterTheAppsLookJoins {
        clock.scene.sender.gone(&den);
        clock.pass(1000);
        clock.scene.act(Act::Auto("den"));
    }
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    clock.scene.configured.store(true, Ordering::Relaxed);
    if app {
        clock.one_app = true;
        clock.app_plays();
    }
    if system {
        clock.scene.act(Act::UnplugQuietly(HEADSET));
        clock.follow = Some(clock.ms + 50);
    }
    clock.pass(1000);
    let (first, last) = row.on();
    clock.scene.act(Act::On(first));
    if row.there_and_back() {
        let audio = clock.scene.app().audio_mut();
        audio.fail_output(DESK, Some(BackendError::DeviceBusy));
    }
    clock.scene.act(Act::On(last));
    if last == "den" {
        clock.pass(500);
        clock.scene.sender.state(&den, SpeakerState::Playing);
    }
    clock.pass(5000);
    clock.fade = fade;
    clock.after_a_look((10_500 - poll - before.unwrap_or(0)) % 500);
    let off = clock.ms + before.unwrap_or(0);
    clock.app_looks_at(off, poll as i64);
    let playing = clock.scene.app().audio_mut().playing_ids().join(" ");
    let playing = playing.replace("{0.0.0.00000000}.", "");
    let began = clock.switch();
    let there = clock.sounds_at();
    clock.premise(there == CABLE, "the sound isn't on the silent output");
    let mut fades = Vec::new();
    if let Some(before) = before {
        fades.push(clock.is_moved(app, system));
        clock.pass(before);
    }
    clock.change("the Off");
    clock.scene.act(Act::Off(first));
    match row {
        Within::TheLastOff | Within::TheLastOffThenStop => clock.scene.act(Act::Off("den")),
        Within::AfterTheAppsLook => {
            let audio = clock.scene.app().audio_mut();
            audio.apply_on_demand(vec![Action::Release(id_of(&den))]);
        }
        Within::AfterTheAppsLookJoins => {
            clock.scene.act(Act::UnplugQuietly(SPEAKERS));
            clock.follow = Some(clock.ms + 50);
        }
        _ => {
            let on = clock.speaker_is_on();
            clock.premise(on, "the held desk doesn't count as on");
        }
    }
    clock.app_plays();
    clock.note();
    let mut hears = Hears::default();
    hears.pass(&mut clock, away_at);
    let (away, back) = if app {
        ("system", PLAYER_KEY)
    } else {
        (PLAYER_KEY, "system")
    };
    if row.there_and_back() {
        clock.source(away);
        clock.app_plays();
    }
    hears.pass(&mut clock, poll.saturating_add_signed(moves) - away_at);
    fades.push(format!("at the move {}", clock.fades()));
    if before.is_none() {
        fades.push(clock.is_moved(app, system));
    }
    hears.pass(&mut clock, next);
    let fading = &clock.scene.app().audio_mut().retiring;
    let streams = fading.iter().filter(|one| one.session.is_some()).count();
    let (all, late) = (fading.len(), next > 500);
    clock.premise(late || all > 0, "no fade at the next act");
    let streams_too = row.last_off() && moves < 0;
    clock.premise(late || streams == 0 || streams_too, "a stream's own fade");
    fades.push(format!("at the next act {}", clock.fades()));
    match row {
        Within::TheAppsTurn | Within::TheSystemsTurn => {
            SETTING_TAKES.set(if slow { 40 } else { 0 });
            clock.at_act("the source goes back");
            clock.source(back);
            SETTING_TAKES.set(0);
            clock.scene.app().audio_mut().fail_output(DESK, None);
        }
        Within::AfterTheAppsLookJoins => {
            clock.scene.sender.appear(&den);
            hears.pass(&mut clock, 1000);
            clock.scene.sender.state(&den, SpeakerState::Playing);
        }
        _ => clock.scene.act(Act::On(SPEAKERS)),
    }
    if row == Within::TheLastOffThenStop {
        hears.pass(&mut clock, 20);
        clock.scene.act(Act::Stop);
    }
    clock.app_plays();
    clock.note();
    // A held output is tried again within 12 s.
    hears.pass(&mut clock, 13_000);
    let began = format!("copies on [{playing}], {began}");
    way_out(clock, &hears, fades, &began, off, false, false);
}

/// What comes twice inside the fade of the only copy, which his pick ended.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Twice {
    SourceAndBack,
    StopThenStart,
    OffThenOn,
}

/// His pick ends the only copy early, and the next two acts come while it still fades, with and without a poll between.
#[test]
fn clock_two_acts_as_his_own_copy_fades() {
    let (mut failed, mut promised) = (0, 0);
    // Ours hears of the pick after 50 ms, and its fade begins there. A phase below the age has a poll between.
    let ages: [(u64, &[u64]); 5] = [
        (40, &[60]),
        (60, &[160, 240]),
        (100, &[60, 100]),
        (400, &[60]),
        (460, &[60, 160]),
    ];
    for twice in [Twice::SourceAndBack, Twice::StopThenStart, Twice::OffThenOn] {
        for linux in [false, true] {
            for fade in [200, 500] {
                for (phase, young) in ages {
                    let old = [3500, 10_000];
                    for (picked, gap) in young
                        .iter()
                        .chain(&old)
                        .flat_map(|&picked| [(picked, 30), (picked, 100)])
                    {
                        // The second act comes inside that fade.
                        if picked < 1000 && picked + gap >= fade + 50 {
                            continue;
                        }
                        let scene = std::panic::AssertUnwindSafe(|| {
                            twice_in_the_early_fade(twice, linux, (fade, phase, picked, gap));
                        });
                        promised += 1;
                        failed += u32::from(std::panic::catch_unwind(scene).is_err());
                    }
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// The headset as the only speaker, set as every row here has it, and the default still on the silent output.
fn only_on(kind: &str, linux: bool, id: &'static str) -> Clock {
    only_on_from(kind, linux, id, true)
}

/// `configured`: whether he chose the default himself before the stream.
fn only_on_from(kind: &str, linux: bool, id: &'static str, configured: bool) -> Clock {
    QUIET.set(true);
    let mut clock = Clock::new(kind, linux, 0.6, true, false);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    clock.scene.configured.store(configured, Ordering::Relaxed);
    clock.pass(1000);
    clock.scene.act(Act::On(id));
    clock.pass(5000);
    clock.copy_is_on(&[id]);
    let there = clock.sounds_at();
    clock.premise(there == CABLE, "the sound isn't on the silent output");
    clock
}

fn twice_in_the_early_fade(
    twice: Twice,
    linux: bool,
    (fade, phase, picked, gap): (u64, u64, u64, u64),
) {
    let said = match twice {
        Twice::SourceAndBack => "the source to an app and back",
        Twice::StopThenStart => "his Stop and Start",
        Twice::OffThenOn => "his Off and On",
    };
    let kind = format!(
        "{said} as his own copy fades, the whole system, moved {picked} ms before, \
         {phase} ms after a look, fade {fade}, gap {gap}"
    );
    let mut clock = only_on(&kind, linux, HEADSET);
    clock.fade = fade;
    clock.after_a_look((phase + 10_000 - picked) % 500);
    clock.pick_default();
    clock.pass(picked);
    let off = clock.ms;
    let began = clock.switch();
    let between = picked >= 1000 || phase < picked;
    let mut fades = vec![format!(
        "a poll between {between}, at the change {}",
        clock.fades()
    )];
    let fading = clock.scene.app().audio_mut().retiring.len();
    let early = env!("CARGO_PKG_VERSION") != "0.9.4" && picked < 1000;
    clock.premise(!early || fading > 0, "his own copy no longer fades");
    clock.change("the first act");
    match twice {
        Twice::SourceAndBack => clock.source(PLAYER_KEY),
        Twice::StopThenStart => clock.scene.act(Act::Stop),
        Twice::OffThenOn => clock.scene.act(Act::Off(HEADSET)),
    }
    clock.note();
    let mut hears = Hears::default();
    hears.pass(&mut clock, gap);
    fades.push(format!("at the second act {}", clock.fades()));
    match twice {
        Twice::SourceAndBack => clock.source("system"),
        Twice::StopThenStart => clock.scene.act(Act::Start),
        Twice::OffThenOn => clock.scene.act(Act::On(HEADSET)),
    }
    clock.note();
    hears.pass(&mut clock, 6000);
    way_out(clock, &hears, fades, &began, off, false, false);
}

/// The rows ours took the silent output once more in, on a quick machine: twenty plays, each with the app's own log.
#[test]
fn clock_the_source_there_and_back_twenty_times() {
    let (mut failed, mut promised) = (0, 0);
    for play in 1..=20 {
        PLAY.set(Some(play));
        for picked in [3500, 10_000] {
            let scene = std::panic::AssertUnwindSafe(|| {
                twice_in_the_early_fade(Twice::SourceAndBack, true, (500, 460, picked, 100));
            });
            promised += 1;
            failed += u32::from(std::panic::catch_unwind(scene).is_err());
        }
        for picked in [50, 3500, 10_000] {
            let scene = std::panic::AssertUnwindSafe(|| {
                follows(Then::SourceAndBack, false, false, (500, picked, 400, 50));
            });
            promised += 1;
            failed += u32::from(std::panic::catch_unwind(scene).is_err());
        }
    }
    PLAY.set(None);
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// His pick, then the silent output is gone before either version has looked, once ours has, and once both have.
#[test]
fn clock_the_silent_output_goes_after_his_pick() {
    let (mut failed, mut promised) = (0, 0);
    for linux in [false, true] {
        for id in [SPEAKERS, HEADSET] {
            for phase in [100, 400] {
                for picked in [20, 100, 300, 1000, 3500, 10_000] {
                    let scene = std::panic::AssertUnwindSafe(|| {
                        let kind = format!(
                            "his pick, then the silent output is gone, the {} on, the whole system, \
                             moved {picked} ms before, {phase} ms after a look, fade 200, gap 0",
                            short(id)
                        );
                        let mut clock = only_on(&kind, linux, id);
                        clock.fade = 200;
                        clock.after_a_look((phase + 10_000 - picked) % 500);
                        clock.pick_default();
                        clock.pass(picked);
                        let off = clock.ms;
                        let began = clock.switch();
                        clock.at_act("the silent output goes");
                        clock.change("the silent output is gone");
                        clock.scene.act(Act::UnplugQuietly(CABLE));
                        clock.follow = Some(clock.ms + 50);
                        clock.note();
                        let mut hears = Hears::default();
                        hears.pass(&mut clock, 6000);
                        way_out(clock, &hears, Vec::new(), &began, off, false, false);
                    });
                    promised += 1;
                    failed += u32::from(std::panic::catch_unwind(scene).is_err());
                }
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

const CALLER_KEY: &str = "app:2001:call.exe";

/// The source goes from one app to another on Windows while the first plays on: how loud it is on its own output.
#[test]
fn clock_the_source_goes_from_one_app_to_another() {
    let (mut failed, mut promised) = (0, 0);
    for id in [SPEAKERS, HEADSET] {
        for set in [None, Some(0.3), Some(0.8)] {
            for (fade, phase) in [(20, 100), (200, 400), (500, 100)] {
                let scene = std::panic::AssertUnwindSafe(|| {
                    from_app_to_app(id, set, fade, phase);
                });
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

fn from_app_to_app(id: &'static str, set: Option<f32>, fade: u64, phase: u64) {
    QUIET.set(true);
    let kind = format!(
        "one app to another, the first plays on, the {} on, his level of the speakers {:.2}{}, fade {fade}, {phase} ms after a look",
        short(id),
        set.unwrap_or(0.5),
        if set.is_some() {
            " set while it streams"
        } else {
            ""
        },
    );
    let mut clock = Clock::new(&kind, false, 0.6, true, true);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    for id in [SPEAKERS, HEADSET, DESK] {
        clock.scene.act(Act::Row(id, 60.0));
    }
    clock.scene.act(Act::Master(50.0));
    clock.one_app = true;
    clock.app_plays();
    clock.pass(1000);
    clock.scene.act(Act::On(id));
    let audio = clock.scene.app().audio_mut();
    audio.add_app(CALLER, "call.exe");
    audio.open_session(CALLER, DESK);
    clock.pass(5000);
    if let Some(set) = set {
        clock.scene.act(Act::Told(SPEAKERS, set));
        clock.pass(3000);
    }
    let there = clock.sounds_at();
    clock.premise(there == CABLE, "the first app isn't on the silent output");
    clock.fade = fade;
    clock.after_a_look(phase);
    clock.change("the source goes to the other app");
    clock.source(CALLER_KEY);
    clock.app_plays();
    clock.note();
    let mut hears = Hears::default();
    hears.pass(&mut clock, 6000);
    let fake = clock.apps.as_ref().expect("Windows");
    let moved = fake.0.borrow().output("call.exe", Role::Console);
    clock.premise(moved.contains(CABLE), "the other app isn't streamed");
    let plays_on = clock.app_setting();
    meant(
        clock,
        &hears,
        &format!("the first app's setting {plays_on}"),
    );
}

/// Another app starts to use the silent output while the whole system streams on Windows.
#[test]
fn clock_another_app_takes_the_silent_output() {
    let (mut failed, mut promised) = (0, 0);
    for id in [SPEAKERS, HEADSET, DESK] {
        for phase in [100, 400] {
            for since in [500, 1500, 2500] {
                let scene = std::panic::AssertUnwindSafe(|| {
                    let kind = format!(
                        "another app takes the silent output, the {} on, his level of the speakers 0.50, \
                         {phase} ms after a look {since} ms after the default's",
                        short(id)
                    );
                    let mut clock = only_on(&kind, false, id);
                    let seen = clock.checks.0;
                    while clock.checks.0 == seen {
                        clock.pass(10);
                    }
                    clock.pass(since - 500);
                    clock.after_a_look(phase);
                    clock.change("another app records the silent output");
                    // HEAD ONLY
                    let mut fake = clock.scene.fake.0.borrow_mut();
                    let cable = fake.endpoints.iter_mut().find(|one| one.id == CABLE);
                    cable.expect("plugged in").relayed = true;
                    drop(fake);
                    // HEAD ONLY ENDS
                    let audio = clock.scene.app().audio_mut();
                    audio.add_app(CALLER, "call.exe");
                    audio.open_session(CALLER, CABLE);
                    clock.note();
                    let mut hears = Hears::default();
                    hears.pass(&mut clock, 8000);
                    let at = short(&clock.console());
                    meant(clock, &hears, &format!("default {at}"));
                });
                promised += 1;
                failed += u32::from(std::panic::catch_unwind(scene).is_err());
            }
        }
    }
    tell_rows(promised, failed);
    assert_eq!(failed, 0, "scenes that broke off");
}

/// A row 0.9.4 differs in on purpose: the computer's own sound while it streams, and after his Stop.
fn meant(mut clock: Clock, hears: &Hears, at: &str) {
    let (heard, sounds) = Hears::now(&mut clock);
    clock.change("Stop");
    clock.scene.act(Act::Stop);
    clock.app_plays();
    clock.note();
    let mut after = Hears::default();
    after.pass(&mut clock, 4000);
    let (last, lasts) = Hears::now(&mut clock);
    let last_ends = clock.where_it_is();
    println!(
        "MEANT {} {} | {at} | {} | {} | ends at {heard:.4} {sounds} | {} | {} | ends at {last:.4} {lasts}, {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        hears.spans(),
        hears.own_sound(),
        after.spans(),
        after.own_sound(),
        last_ends,
    );
    clock.end();
}

impl Clock {
    /// Linux has nothing that moves an app: no row may stand one in. Said once in a run.
    fn linux_moves_no_app(&mut self) {
        if !self.one_app || self.apps.is_some() {
            return;
        }
        let none = self.scene.app().audio_mut().app_output.is_none();
        self.premise(none, "an app mover on Linux");
        if !APP_STAYS.replace(true) {
            let at = short(&self.sounds_at());
            let (heard, sounds) = Hears::now(self);
            println!(
                "STAYS {} Linux: the app keeps its own output, {at}, heard at {heard:.4}: {sounds}, in {}",
                env!("CARGO_PKG_VERSION"),
                self.name
            );
        }
    }

    /// A row whose premise fails is of something else, so it ends there and counts as not played.
    fn premise(&self, met: bool, what: &str) {
        let version = env!("CARGO_PKG_VERSION");
        if !met {
            println!("UNMET {version} {}: {what}", self.name);
            panic!("{}: {what}", self.name);
        }
    }

    /// The fades at an act: one runs unless the row is of none, and it is no stream's where the stream runs on.
    fn fading(&mut self, when: &str, row: Then) -> String {
        let retiring = &self.scene.app().audio_mut().retiring;
        let streams = retiring.iter().filter(|one| one.session.is_some()).count();
        let all = retiring.len();
        let ends = matches!(row, Then::HisOn | Then::HisStart | Then::Joins)
            || matches!(row, Then::DeskThenOn | Then::DeskThenJoins)
            || row.two_off();
        let later = matches!(row, Then::SourceAndBackLater | Then::LostThenJoinsLater);
        let back = when == "at the way back";
        if self.twin {
            // Everything has settled long before.
        } else if !later {
            self.premise(all > 0, &format!("no fade {when}"));
            self.premise(ends || back || streams == 0, "a stream's own fade");
        } else if when != "at the Off" {
            self.premise(all == 0 || back, "a fade in the control");
        }
        format!("{when} {all} fades, {streams} a stream's")
    }

    /// Whether the app has read where he moved the sound, and what the default's switch is at.
    fn switch(&mut self) -> String {
        let audio = self.scene.app().audio_mut();
        let read = audio.held_out().iter().any(|id| id == HEADSET);
        format!(
            "his move read {read}, engaged {}, switched {}, held out {}",
            audio.default_switch.engaged(),
            audio.default_switch.switched(),
            audio.default_switch.holds_out_default(),
        )
    }

    /// The one app or the default goes to the headset, by him or as the system does it, and from where.
    fn is_moved(&mut self, app: bool, system: bool) -> String {
        let from = short(&self.sounds_at());
        let stays = system && self.scene.linux;
        if app {
            let fake = self.apps.as_ref().expect("Windows");
            let headset = crate::audio::app_output::render_interface(HEADSET);
            for role in [Role::Console, Role::Multimedia] {
                fake.0.borrow_mut().put("player.exe", role, &headset);
            }
            self.app_plays();
        } else if system {
            // Linux keeps the output the app configured while it is there.
            self.comes_back(HEADSET);
            if !stays {
                self.default_to(
                    HEADSET,
                    "Windows moves it to the headset as it is plugged in",
                );
            }
        } else {
            self.pick_default();
        }
        let to = self.sounds_at();
        self.premise(stays || to == HEADSET, "the sound isn't where it was moved");
        let why = if stays {
            ", NOT PLAYED: Linux keeps the default the app configured"
        } else {
            ""
        };
        format!("the sound goes from {from} to {}{why}", short(&to))
    }

    fn silent_is_back(&mut self) {
        let at = self.scene.gone.iter().position(|one| one.id == CABLE);
        let back = self.scene.gone.remove(at.expect("unplugged"));
        self.scene.fake.0.borrow_mut().endpoints.push(back);
        let audio = self.scene.app().audio_mut();
        audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        self.follow = Some(self.ms + 50);
    }

    /// An app AudioSync moved for a call back to the speakers, paused since; he moves it to the headset.
    fn moves_a_call(&mut self) {
        let audio = self.scene.app().audio_mut();
        audio.add_app(CALLER, "call.exe");
        let at = CALL_PLAN.get().map_or(SPEAKERS, |plan| plan.pinned);
        let (mut endpoints, mut store) = audio.app_output.take().expect("Windows");
        let process = crate::audio::app_output::tests::process(CALLER, "call.exe");
        let _ = audio
            .app_redirect
            .pin(endpoints.as_mut(), store.as_mut(), at, &[process]);
        audio.app_output = Some((endpoints, store));
        let pinned = self.calls_kept();
        self.premise(pinned == 1, "the call's app isn't moved");
        let fake = self.apps.as_ref().expect("Windows");
        let put = fake.0.borrow().output("call.exe", Role::Console);
        let same = put == crate::audio::app_output::render_interface(at);
        self.premise(same, "his own move would name that output another way");
        if CALL_PLAN.get().is_some() {
            self.tell_the_call("as the app put it there");
        }
    }

    /// Where the call's app and the one app are by each role, the default, and the record on disk.
    fn tell_the_call(&mut self, when: &str) {
        let name = |set: &str| {
            let mut outputs = [SPEAKERS, HEADSET, DESK, CABLE].into_iter();
            outputs
                .find(|id| set.contains(*id))
                .map_or("none".to_owned(), short)
        };
        let fake = self.apps.as_ref().expect("Windows").0.borrow();
        let at = |exe| {
            let [one, two] = [Role::Console, Role::Multimedia].map(|role| fake.output(exe, role));
            format!("{} and {}", name(&one), name(&two))
        };
        let default = self.scene.fake.0.borrow();
        let default = [&default.console, &default.multimedia]
            .map(|id| id.as_deref().map_or("none".to_owned(), short));
        let disk = APP_DISK.with_borrow(|disk| {
            let disk = disk.as_ref().expect("Windows").0.borrow();
            disk.record.as_ref().map_or("nothing".to_owned(), |record| {
                format!(
                    "{} apps and {} calls put on {}",
                    record.apps.len(),
                    record.calls.len(),
                    name(&record.original)
                )
            })
        });
        let line = format!(
            "{when}: call {}; player {}; default {} and {}; disk {disk}",
            at("call.exe"),
            at("player.exe"),
            default[0],
            default[1]
        );
        CALL_TOLD.with_borrow_mut(|told| told.push(line));
    }

    fn call_told(&self) {
        let writes = WRITES.with_borrow(|[_, apps]| apps.join(", "));
        println!(
            "CALLED {} {} | {} | writes [{writes}]",
            env!("CARGO_PKG_VERSION"),
            self.name,
            CALL_TOLD.take().join(" | ")
        );
    }

    fn calls_kept(&mut self) -> usize {
        let record = self.scene.app().audio_mut().app_redirect.record();
        record.map_or(0, |record| record.calls.len())
    }

    fn where_it_is(&mut self) -> String {
        let roles = self.apps.as_ref().map(|fake| {
            let fake = fake.0.borrow();
            let at = |exe: &str, role| {
                let set = fake.output(exe, role);
                let mut outputs = [SPEAKERS, HEADSET, DESK, CABLE].into_iter();
                outputs
                    .find(|id| set.contains(*id))
                    .map_or("none".to_owned(), short)
            };
            format!(
                " and {}, the call's app's {}",
                at("player.exe", Role::Multimedia),
                at("call.exe", Role::Console)
            )
        });
        let multimedia = self.scene.fake.0.borrow().multimedia.clone();
        let multimedia = multimedia.as_deref().map_or("none".to_owned(), short);
        format!(
            "default {} and {}, the app's setting {}{}, calls kept {}",
            short(&self.console()),
            multimedia,
            self.app_setting(),
            roles.unwrap_or_default(),
            self.calls_kept()
        )
    }
}

/// At a last Off the found level and the default, or the one app, go back in the order of 0.9.4.
#[test]
fn clock_the_level_before_the_output_goes_back() {
    // No app is moved on Linux, so none goes back.
    for (app, linux) in [(false, false), (false, true), (true, false)] {
        for fade in [200, 500] {
            for phase in [100, 400] {
                level_first(app, linux, fade, phase);
            }
        }
    }
}

fn level_first(app: bool, linux: bool, fade: u64, phase: u64) {
    QUIET.set(true);
    let what = if app { "the app" } else { "the default" };
    let name = format!("{what} goes back, fade {fade}, Off {phase} ms after a look");
    let mut clock = Clock::new(&name, linux, 0.6, true, app);
    clock.scene.configured.store(true, Ordering::Relaxed);
    clock.scene.act(Act::Told(SPEAKERS, 0.5));
    if app {
        clock.one_app = true;
        clock.app_plays();
    }
    clock.scene.act(Act::On(SPEAKERS));
    clock.pass(5000);
    clock.copy_is_on(&[SPEAKERS]);
    clock.scene.act(Act::Told(SPEAKERS, 0.9));
    clock.pass(3000);
    clock.fade = fade;
    clock.after_a_look(phase);
    clock.change("Off");
    clock.sent.clear();
    clock.scene.act(Act::Off(SPEAKERS));
    clock.note();
    let mut hears = Hears::default();
    hears.pass(&mut clock, 3000);
    println!(
        "PAYBACK {} {} | [{}] | {}",
        env!("CARGO_PKG_VERSION"),
        clock.name,
        clock.sent.join(", "),
        hears.own_sound(),
    );
    clock.end();
}

/// The one app's outputs, each change noted in the order the app sends it.
struct NotedApps(crate::audio::app_output::tests::Shared<crate::audio::app_output::tests::Fake>);

impl crate::audio::app_output::AppEndpoints for NotedApps {
    fn app_default(&mut self, pid: u32, role: Role) -> Result<String, String> {
        self.0.app_default(pid, role)
    }

    fn set_app_default(&mut self, pid: u32, role: Role, device: &str) -> Result<(), String> {
        let ids = [SPEAKERS, HEADSET, DESK, CABLE];
        let to = ids.into_iter().find(|id| device.contains(*id));
        let to = to.map_or("none".to_owned(), short);
        crate::audio::mock::note_sent(&format!("app {to}"), 0.0);
        let (at, app) = (NOW.get(), if pid == CALLER { "call" } else { "player" });
        WRITES.with_borrow_mut(|[_, apps]| {
            let step = STEP.with_borrow(Clone::clone);
            apps.push(format!("{app} {role:?} {to} at {at} ms in {step}"));
        });
        setting_takes_its_time();
        written(1);
        self.0.set_app_default(pid, role, device)
    }
}
