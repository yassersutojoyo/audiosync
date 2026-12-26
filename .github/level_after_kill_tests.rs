//! Where an output's own volume ends after a kill, the same steps on any
//! version: found at 0.9, played at 0.5, killed, turned to 0.2 by the user.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use audiosync_airplay::sender::SpeakerState;
use audiosync_core::policy::speakers::SpeakerKey;

use crate::adapter::AudioAdapter;
use crate::audio::airplay::tests::{FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN};
use crate::audio::default_output::Candidate;
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared};
use crate::audio::mock::MockBackend;
use crate::audio::test_cells::SyncRefCell;
use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
use crate::debug_log::{DebugLog, test_dir};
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
fn press_after_stop(linux: bool, heard: bool, held: bool, polled: bool, ms: u64) -> Vec<f32> {
    let dir = test_dir(&format!("press-{linux}-{heard}-{held}-{polled}-{ms}"));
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
    app.set_speaker_enabled(&format!("lc:{SPEAKERS}"), true);
    turn(&mut app, SPEAKERS, 0.6);
    if heard {
        polls(&mut app, 6);
    }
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
    vec![alone, playing, read, pressed, ended, quit]
}

#[test]
fn twin_volume_down_after_a_stop() {
    let version = env!("CARGO_PKG_VERSION");
    for linux in [false, true] {
        for heard in [false, true] {
            for held in [false, true] {
                for polled in [false, true] {
                    for ms in [20, 100, 200, 380, 500] {
                        let levels = press_after_stop(linux, heard, held, polled, ms);
                        println!(
                            "LEVEL {version} press linux {linux}, heard {heard}, fade held {held}, \
                             polled first {polled}, {ms} ms: \
                             alone, playing, read, pressed, ended, quit {levels:?}"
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
