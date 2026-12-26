//! A settings file 0.9.4 wrote, with speakers in two zones, opened by any
//! version: the gain of every speaker, and what the file holds afterwards.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::*;
use audiosync_airplay::discovery::Device;
use audiosync_airplay::volume::Volume;
use audiosync_cast::host::{AttemptId, HostEvent};
use audiosync_cast::session::SessionEvent;
use audiosync_cast::status::{ControlType, DeviceVolume as CastVolume};
use audiosync_core::policy::speakers::SpeakerKey;
use audiosync_core::volume::gain_for_position;

use crate::adapter::AudioAdapter;
use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN, LIVING, id as cast_id};
use crate::audio::default_output::tests::{CABLE, Calls, Fake, SPEAKERS, Shared};
use crate::audio::mock::MockBackend;
use crate::audio::test_cells::SyncRefCell;
use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
use crate::debug_log::{DebugLog, test_dir};
use crate::settings::{self, DefaultRecordFile, SettingsFile};
use crate::ui_model::Backend;

const HEADSET: &str = "{0.0.0.00000000}.headset";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Zone 40: the first three, zone 15: the rest.
const ALL: [&str; 6] = [SPEAKERS, "den", KITCHEN, HEADSET, "hall", LIVING];
const ROWS: [f64; 6] = [60.0, 80.0, 60.0, 80.0, 60.0, 80.0];

struct Home {
    app: Option<AudioAdapter<MockBackend>>,
    path: PathBuf,
    linux: bool,
    name: String,
    fake: Shared<Fake>,
    air: [Device; 2],
    sender: FakeAirPlay,
    sent: BTreeMap<String, f64>,
    master: f64,
    cast: FakeCast,
    /// The volume each Cast device is at, which it keeps between runs.
    at: BTreeMap<String, f64>,
    seen: usize,
    started: usize,
    attempt: u64,
}

impl Home {
    fn new(name: &str, linux: bool, file: Option<&Path>) -> Home {
        let folder = name.replace([' ', ','], "-");
        let dir = test_dir(&format!("zones-{folder}-{linux}"));
        let path = dir.join(settings::FILE_NAME);
        if let Some(file) = file {
            std::fs::copy(file, &path).expect("copied");
        }
        let calls = Calls::default();
        Home {
            app: None,
            path,
            linux,
            name: name.to_owned(),
            fake: Shared(Arc::new(SyncRefCell::new(Fake::new(&calls)))),
            air: [device(1, "Den", OPEN_TXT), device(2, "Hall", OPEN_TXT)],
            sender: FakeAirPlay::new(),
            sent: BTreeMap::new(),
            master: 1.0,
            cast: FakeCast::default(),
            // What the devices were last sent at the zones' rows.
            at: [(KITCHEN.to_owned(), 0.24), (LIVING.to_owned(), 0.12)].into(),
            seen: 0,
            started: 0,
            attempt: 0,
        }
    }

    fn launch(&mut self) {
        let mut audio = MockBackend::empty();
        for id in [SPEAKERS, HEADSET] {
            audio.connect_output_as(id, id, OutputKind::BuiltIn);
            audio.set_output_level(id, 0.5);
        }
        audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        let console = self.fake.0.borrow().console.clone();
        if let Some(console) = console {
            audio.set_default_output(&console);
        }
        if self.linux {
            audio.hold_out_default_sink();
        }
        let records = DefaultRecordFile(Some(self.path.clone()));
        audio.set_default_switch(Box::new(self.fake.clone()), Box::new(records));
        self.sender = FakeAirPlay::new();
        for device in &self.air {
            self.sender.appear(device);
        }
        self.sent.clear();
        self.master = 1.0;
        audio.set_airplay(self.sender.link(), None);
        self.cast = FakeCast::default();
        let port = audiosync_cast::discovery::DEVICE_PORT;
        self.cast.announce(KITCHEN, "Kitchen", port);
        self.cast.announce(LIVING, "Bath", port);
        (self.seen, self.started, self.attempt) = (0, 0, 0);
        audio.set_cast(self.cast.link());
        let file = SettingsFile::at(self.path.clone());
        let app =
            AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
        self.app = Some(app);
        self.polls(2);
    }

    fn app(&mut self) -> &mut AudioAdapter<MockBackend> {
        self.app.as_mut().unwrap()
    }

    fn play(&mut self) {
        self.app().set_running(true);
        self.polls(4);
    }

    fn key(&self, id: &str) -> String {
        match id {
            "den" => SpeakerKey::AirPlay(id_of(&self.air[0])),
            "hall" => SpeakerKey::AirPlay(id_of(&self.air[1])),
            KITCHEN | LIVING => SpeakerKey::Cast(id.to_owned()),
            id => SpeakerKey::Local(id.to_owned()),
        }
        .to_string()
    }

    fn on(&mut self, id: &str, on: bool) {
        let key = self.key(id);
        self.app().set_speaker_enabled(&key, on);
        self.polls(4);
    }

    /// The devices answer what they are sent.
    fn answer(&mut self) {
        for call in self.sender.take_calls() {
            match call {
                Call::Add { id, volume, .. } | Call::Volume(id, volume) => {
                    let gain = match volume {
                        Volume::Db(db) => 10_f64.powf(db / 20.0),
                        Volume::Muted => 0.0,
                    };
                    self.sent.insert(id, gain);
                }
                Call::Remove(id) => drop(self.sent.remove(&id)),
                Call::MasterGain(gain) => self.master = gain,
                _ => {}
            }
        }
        let Some(on) = self.app().audio_mut().cast_enabled() else {
            return;
        };
        let (next, volumes, started) = {
            let state = self.cast.state();
            let started: Vec<Option<f64>> = Vec::new();
            let started = [started, state.start_levels.clone()].concat(); // HEAD ONLY
            (state.next, state.volumes.clone(), started)
        };
        let mut level = volumes[self.seen..].last().copied();
        self.seen = volumes.len();
        if level.is_none() && started.len() > self.started {
            level = started.last().copied().flatten();
        }
        self.started = started.len();
        let new = next != self.attempt;
        self.attempt = next;
        let sent = level.is_some();
        if let Some(level) = level {
            self.at.insert(on.clone(), level);
        }
        if next == 0 || !(new || sent) {
            return;
        }
        let volume = CastVolume {
            level: self.at[&on],
            has_level: true,
            muted: false,
            control_type: ControlType::Attenuation,
            step_interval: None,
        };
        for event in [SessionEvent::Playing, SessionEvent::Volume(volume, false)] {
            self.cast.report(HostEvent::Session {
                attempt: AttemptId(next),
                device: cast_id(&on),
                event,
            });
        }
    }

    fn polls(&mut self, count: u32) {
        for at in 0..count {
            let audio = self.app().audio_mut();
            for entry in &mut audio.retiring {
                entry.since -= Duration::from_millis(500);
            }
            audio.hold_ui_loop(Duration::from_millis(500));
            if at % 3 == 0 {
                audio.default_checked = None;
            }
            self.app().poll();
            self.answer();
        }
    }

    fn tell(&mut self, moment: &str) {
        let (version, linux, name) = (VERSION, self.linux, self.name.clone());
        let master = self.app().snapshot().master_volume;
        let starts = self.app().audio_mut().driver().start_gains().to_vec();
        for id in ALL {
            let key = self.key(id);
            let gain = match id {
                "den" | "hall" => {
                    let of = &self.air[usize::from(id == "hall")];
                    self.sent.get(&id_of(of)).map(|gain| gain * self.master)
                }
                KITCHEN | LIVING => {
                    let on = self.app().audio_mut().cast_enabled().as_deref() == Some(id);
                    on.then(|| self.at[id] * gain_for_position(master))
                }
                _ => {
                    let audio = self.app().audio_mut();
                    let params = audio.playing_params(id);
                    let own = audio.driver_mut().endpoint_volume(id).unwrap().level;
                    params.map(|params| f64::from(params.gain * own))
                }
            };
            let heard = gain.map_or("off".to_owned(), |gain| {
                format!("{:.3} dB", 20.0 * gain.max(1e-9).log10())
            });
            let state = self.app().snapshot();
            let row = state.speaker(&key).map(|row| (row.own_volume, row.volume));
            let id = id.trim_start_matches("{0.0.0.00000000}.");
            println!("ZONES {version}|{linux}|{name}|{moment}|{id}|{heard}|row {row:?}");
        }
        println!("STARTS {version}|{linux}|{name}|{moment}|{starts:?}|master {master}");
    }

    fn quit(&mut self) {
        self.app().save_settings();
        self.app().shut_down();
        self.app = None;
    }

    /// What of the speakers, zones and presets the file holds otherwise than
    /// the one it was copied from.
    fn compare(&self, file: &Path, moment: &str) {
        let read = |path: &Path| -> serde_json::Value {
            serde_json::from_slice(&std::fs::read(path).expect("read")).expect("JSON")
        };
        let (was, now) = (read(file), read(&self.path));
        let (version, linux, name) = (VERSION, self.linux, &self.name);
        for part in [
            "master_volume",
            "outputs",
            "airplay",
            "speaker_zones",
            "speaker_presets",
        ] {
            let (was, now) = (&was[part], &now[part]);
            let what = if was == now {
                "same".to_owned()
            } else {
                format!("was {was}|now {now}")
            };
            println!("FILE {version}|{linux}|{name}|{moment}|{part}|{what}");
        }
    }

    fn zone(&mut self, name: &str) -> String {
        let zones = self.app().snapshot().zones;
        let zone = zones.iter().find(|zone| zone.name == name);
        zone.expect("made").id.clone()
    }

    fn make_zone(&mut self, first: &str, name: &str, volume: f64) {
        let key = self.key(first);
        self.app().new_zone_with(&key, name);
        let id = self.zone(name);
        self.app().set_zone_volume(&id, volume);
        self.polls(1);
    }

    fn join(&mut self, id: &str, name: &str) {
        let (key, zone) = (self.key(id), self.zone(name));
        self.app().move_to_zone(&key, &zone);
        self.polls(1);
    }

    fn keep(&mut self, name: &str) {
        Backend::save_preset(self.app(), name).expect("saved");
        self.polls(1);
    }
}

/// 0.9.4 writes the file: the presets are named after when they were saved.
fn write_down(file: &Path, linux: bool) {
    let mut home = Home::new("written", linux, None);
    home.launch();
    Backend::set_master_volume(home.app(), 55.0);
    home.play();
    for (id, row) in ALL.into_iter().zip(ROWS) {
        home.on(id, true);
        let key = home.key(id);
        Backend::set_speaker_volume(home.app(), &key, row);
        home.polls(2);
    }
    home.on(KITCHEN, true);
    let others = [SPEAKERS, KITCHEN, HEADSET, "hall"];
    for id in others {
        home.on(id, false);
    }
    home.keep("Den alone, before it joined");
    for id in others {
        home.on(id, true);
    }
    home.make_zone(SPEAKERS, "Up", 40.0);
    home.make_zone(HEADSET, "Down", 15.0);
    home.keep("Before the network speakers joined");
    home.make_zone("hall", "Loft", 25.0);
    home.keep("Hall in a zone since deleted");
    let loft = home.zone("Loft");
    home.app().delete_zone(&loft);
    home.join("hall", "Up");
    home.keep("Hall in the zone it left");
    home.join("den", "Up");
    home.join(KITCHEN, "Up");
    home.join("hall", "Down");
    home.join(LIVING, "Down");
    home.keep("In the zones, kitchen");
    home.on(LIVING, true);
    home.keep("In the zones, bath");
    home.on(KITCHEN, true);
    home.tell("before the quit");
    println!("DEVICES {VERSION}|{linux}|{:?}", home.at);
    home.quit();
    std::fs::copy(&home.path, file).expect("kept");
}

fn read_late(file: &Path, linux: bool, on: &[&str]) {
    let name = format!("read late, {} on", on.len());
    let mut home = Home::new(&name, linux, Some(file));
    let aside = home.path.with_extension("held");
    std::fs::rename(&home.path, &aside).expect("moved away");
    std::fs::create_dir(&home.path).expect("a folder stands in its place");
    home.launch();
    for id in on {
        home.on(id, true);
    }
    home.play();
    home.tell("before the read");
    std::fs::remove_dir(&home.path).expect("the folder is removed");
    std::fs::rename(&aside, &home.path).expect("moved back");
    home.polls(2 * KEEP_ASIDE_RETRY_POLLS + 4);
    home.tell("read");
    home.on(LIVING, true);
    home.tell("the other Cast speaker");
    home.on(KITCHEN, true);
    home.quit();
    home.compare(file, "after the quit");
    home.launch();
    home.play();
    home.tell("opened again");
}

#[test]
fn a_file_of_0_9_4_with_zones() {
    let dir = PathBuf::from(std::env::var("ZONES_DIR").expect("where the file is"));
    for linux in [false, true] {
        let file = dir.join(format!("settings-{linux}.json"));
        if VERSION == "0.9.4" && !file.exists() {
            write_down(&file, linux);
        }
        let text = std::fs::read_to_string(&file).expect("0.9.4 wrote it");
        let text: String = text.lines().map(str::trim).collect();
        println!("WRITTEN {linux} {text}");

        let mut home = Home::new("plain", linux, Some(&file));
        home.launch();
        home.play();
        home.tell("started");
        home.on(LIVING, true);
        home.tell("the other Cast speaker");
        home.on(KITCHEN, true);
        home.app().set_running(false);
        home.polls(4);
        home.play();
        home.tell("started again");
        home.quit();
        home.compare(&file, "after the quit");
        home.launch();
        home.play();
        home.tell("opened again");
        home.quit();
        home.compare(&file, "after the second quit");

        read_late(&file, linux, &[SPEAKERS]);
        read_late(&file, linux, &[SPEAKERS, HEADSET, "den", "hall", KITCHEN]);

        let mut home = Home::new("presets", linux, Some(&file));
        home.launch();
        home.play();
        let presets = home.app().snapshot().presets;
        for preset in presets {
            Backend::recall_preset(home.app(), &preset.id);
            home.polls(6);
            home.tell(&format!("preset {}", preset.name));
        }

        let mut home = Home::new("moves", linux, Some(&file));
        home.launch();
        home.play();
        Backend::set_master_volume(home.app(), 70.0);
        home.polls(2);
        home.tell("Master 70");
        Backend::set_master_volume(home.app(), 55.0);
        let up = home.zone("Up");
        home.app().set_zone_volume(&up, 50.0);
        home.polls(2);
        home.tell("zone Up at 50");
        home.app().set_zone_volume(&up, 40.0);
        home.polls(2);
        home.app().save_settings();
        home.compare(&file, "after Master and the zone moved and came back");
        let keys = [SPEAKERS, "den", KITCHEN].map(|id| home.key(id));
        // The zone stays while one is left in it.
        home.join("hall", "Up");
        for key in &keys {
            home.app().remove_from_zone(key);
        }
        home.polls(2);
        home.tell("three taken out, hall moved");
        for key in &keys {
            home.app().move_to_zone(key, &up);
        }
        home.join("hall", "Down");
        home.tell("all put back");
        home.app().save_settings();
        home.compare(&file, "after they were taken out and put back");
    }
}
