//! Whatever order the user does things in, no speaker plays louder than they
//! set it, nor than 0.9.4 did (S70, S71, S472, S521 to S525): the app over
//! the mock driver, the default output's fakes and fake network speakers.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use audiosync_airplay::discovery::Device;
use audiosync_airplay::sender::SpeakerState;
use audiosync_airplay::volume::Volume;
use audiosync_cast::host::{AttemptId, HostEvent};
use audiosync_cast::session::SessionEvent;
use audiosync_core::policy::master_mute::MasterUnmute;
use audiosync_core::policy::speakers::SpeakerKey;
use audiosync_core::volume::{
    device_level, device_volume, gain_for_position, own_joining, zoned_output_gain,
};

use super::*;
use crate::adapter::AudioAdapter;
use crate::audio::airplay::tests::{Call, FakeAirPlay, OPEN_TXT, device, id_of};
use crate::audio::backend::OutputKind;
use crate::audio::cast::tests::{FakeCast, KITCHEN, id as cast_id};
use crate::audio::default_output::tests::{CABLE, Calls, Fake, HEADSET, SPEAKERS, Shared};
use crate::audio::default_output::{Candidate, DefaultEndpoints, Role};
use crate::audio::mock::{MockBackend, VolumeRecord, VolumeWrite};
use crate::audio::test_cells::SyncRefCell;
use crate::data_folder::KEEP_ASIDE_RETRY_POLLS;
use crate::debug_log::{DebugLog, test_dir};
use crate::settings::{self, DefaultRecordFile, Settings, SettingsFile};
use crate::ui_model::Backend;

const DESK: &str = "{0.0.0.00000000}.desk";
/// The desk's endpoint ID in another port.
const DESK_MOVED: &str = "{0.0.0.00000000}.desk-moved";
const REAL: [&str; 4] = [SPEAKERS, HEADSET, DESK, DESK_MOVED];
const STEPS: usize = 40;
const DEN: usize = 3;
const COOKER: usize = 4;
const POLL: u64 = 500;
const SAME_LEVEL: f64 = 0.002;
const SAME_GAIN: f64 = 1e-4;

const AFTER_KILL: &str = "after a kill the default comes back before its volume does";
const OLDER: &str = "a level owed from before a kill (file read late, or output away at the launch) replaces the user's newer one, as in 0.9.4";
const PICKED: &str = "the user picks another default output while a speaker plays";
const UNWRITTEN: &str = "the default output isn't moved while the settings file can't be written";
const UNMUTES: &str =
    "the first unmute after a launch from a Master under 5 goes to 50, as in 0.9.4";
const FOUND_BACK: &str = "a stop puts back the level found at the start over one set since (S472)";
const UNLOOKED: &str =
    "a level set since the app's last look is lost as the stream ends, as in 0.9.4";
const HELD_BACK: &str = "an output another app holds goes back to the level it had when it was last switched on, as in 0.9.4";
const FADES: &str = "an output made the default while it still fades keeps the speaker's level until the fade ends, as in 0.9.4";
const ROW_LOST: &str = "a row moved right before its speaker leaves the network is forgotten at a quit or a kill, as in 0.9.4";
const JOINED: &str = "a speaker that joins a zone keeps the level heard, or the zone's (S518)";
const LOOKED: &str =
    "the computer is back on a speaker for a moment while the late settings file is read";
const RECALLED: &str = "a recall sets the master before an AirPlay speaker's volume, as in 0.9.4";
const LATE_LOWER: &str = "a file read late lowers a volume set after a kill (S525)";
const BUSY_LEVEL: &str = "an output another app holds gets its last played level before the start that fails, as in 0.9.4";
const KILLED: &str =
    "after a kill the volume from before Start goes back over one set in the session, as in 0.9.4";
const MOVED_START: &str = "an output that returns under a new ID starts at its zone's old 100 and is set right in the same call, as in 0.9.4";
const NOWHERE: &str = "the last output left while the default was moved, so it stays on the cable when one is back, as in 0.9.4";
const STUCK: &str = "after a kill the computer is silent until the settings file is read";
/// The checks in a row an app may take to follow what was plugged or left.
const SOON: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Start,
    Stop,
    Quit {
        held: bool,
    },
    Kill {
        held: bool,
    },
    ReadFile,
    Master(f64),
    Mute,
    Row(usize, f64),
    NewZone(usize),
    JoinZone(usize),
    LeaveZone(usize),
    ZoneVolume(f64),
    DeleteZone,
    /// Of an output, or of the default one past the last; the app is told
    /// now or at its next look.
    DeviceLevel(usize, f64, bool),
    DeviceMute(usize, bool),
    Switch(usize, bool),
    Unplug(usize),
    Plug(usize, bool),
    Default(usize),
    Busy(usize, bool),
    Away(usize, bool),
    NetworkPlays(usize),
    AutoConnect(usize),
    SavePreset,
    Recall(usize),
    HoldFades,
    Wait(u64),
}

/// Drawn orders where a level set since the app's last look is lost as the
/// stream ends in 0.9.4 too, so the book doesn't hold it either.
const LOST_IN_BOTH: [u64; 7] = [59, 66, 113, 149, 157, 161, 193];

struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % end
    }

    fn index(&mut self, end: u64) -> usize {
        usize::try_from(self.below(end)).unwrap()
    }

    fn coin(&mut self) -> bool {
        self.below(2) == 0
    }

    fn position(&mut self) -> f64 {
        if self.below(12) == 0 {
            0.0
        } else {
            (1 + self.below(100)) as f64
        }
    }

    fn step(&mut self) -> Step {
        let speaker = self.index(5);
        match self.below(100) {
            0..5 => Step::Start,
            5..10 => Step::Stop,
            10..12 => Step::Quit { held: self.coin() },
            12..15 => Step::Kill { held: self.coin() },
            15..17 => Step::ReadFile,
            17..23 => Step::Master(self.position()),
            23..27 => Step::Mute,
            27..33 => Step::Row(speaker, self.position()),
            33..35 => Step::NewZone(speaker),
            35..37 => Step::JoinZone(speaker),
            37..38 => Step::LeaveZone(speaker),
            38..41 => Step::ZoneVolume(self.position()),
            41..42 => Step::DeleteZone,
            42..50 => {
                let output = self.index(4);
                Step::DeviceLevel(output, self.position() / 100.0, self.coin())
            }
            50..51 => Step::DeviceMute(self.index(3), self.coin()),
            51..65 => Step::Switch(speaker, self.below(3) > 0),
            65..68 => Step::Unplug(self.index(3)),
            68..72 => Step::Plug(self.index(3), self.below(3) == 0),
            72..74 => Step::Default(self.index(3)),
            74..77 => Step::Busy(self.index(3), self.coin()),
            77..80 => Step::Away(DEN + self.index(2), self.coin()),
            80..84 => Step::NetworkPlays(DEN + self.index(2)),
            84..85 => Step::AutoConnect(speaker),
            85..87 => Step::SavePreset,
            87..90 => Step::Recall(self.index(3)),
            90..91 => Step::HoldFades,
            _ => Step::Wait([POLL, POLL, 1500, 2500, 7000][self.index(5)]),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Fault {
    rule: char,
    why: &'static str,
    who: String,
    db: f64,
    step: usize,
}

#[derive(Default)]
struct Outcome {
    fault: Option<Fault>,
    /// Differences from 0.9.4 that are meant.
    named: BTreeMap<&'static str, u64>,
    /// The longest the default was back on a speaker while a file was read.
    looked: Duration,
    checks: BTreeMap<char, u64>,
    /// How often a rare case was met.
    met: BTreeMap<&'static str, u64>,
}

/// An output's own volume: the level the computer has there by itself, and
/// the one the user had while a speaker of AudioSync played there (S472).
#[derive(Clone, Debug, Default)]
struct Dev {
    level: f64,
    own: f64,
    kept: Option<f64>,
    left: Option<f64>,
    /// While AudioSync has the output, the level it is to play at.
    playing: Option<f64>,
    /// The one the user set meanwhile for the computer's own sound there.
    there: Option<f64>,
    /// The level a kill left to put back.
    owed: Option<f64>,
    /// The level from before a kill that 0.9.4 puts back though the user has
    /// turned the output since.
    older: Option<f64>,
    /// A late read put this quieter level back in the call checked now.
    lowered: Option<f64>,
    /// Turned while the app couldn't read its file.
    turned: bool,
    /// The launch put the level from before Start back (0.9.4 `recover`).
    recovered: bool,
    /// This call wrote the level found there.
    put: bool,
    /// Stopped, and an output still faded at the last check.
    stopping: bool,
    /// The level the user last set while it played.
    last: Option<f64>,
    /// The level before the last one set.
    before: Option<f64>,
    /// The kept level from before one set since the app's last look.
    unlooked: Option<f64>,
    /// The System slider moved it from this level while it was off.
    slid: Option<f64>,
    /// Back at the level from before that move.
    unslid: bool,
    overdue: u32,
}

#[derive(Clone, Debug)]
struct KeptPreset {
    id: String,
    master: f64,
    zones: BTreeMap<String, f64>,
    rows: BTreeMap<String, f64>,
    /// A zone changed since, which converts the volumes it kept.
    regrouped: bool,
}

/// What the user set last.
#[derive(Clone, Debug, Default)]
struct Book {
    devs: BTreeMap<String, Dev>,
    /// The speakers' own volumes by key; a Cast speaker's is unknown until set.
    rows: BTreeMap<String, f64>,
    zones: BTreeMap<String, f64>,
    master: f64,
    /// The master 0.9.4 has, which a late settings file could raise.
    master_094: f64,
    unmutes_to: f64,
    master_moved: bool,
    presets: Vec<KeptPreset>,
}

type Moves = Arc<SyncRefCell<Vec<(usize, Option<String>, Instant)>>>;

/// What PipeWire keeps of the default besides the one in use.
#[derive(Default)]
struct Sinks {
    /// The configured one, kept while its output is unplugged.
    configured: Option<String>,
    /// The output the user had, which takes the default as it comes back.
    had: Option<String>,
}

/// The default endpoints, noting after how many volume writes each move came.
struct Ears {
    fake: Shared<Fake>,
    linux: bool,
    record: VolumeRecord,
    moves: Moves,
    sinks: Arc<SyncRefCell<Sinks>>,
}

impl Ears {
    fn note(&self) {
        let now = self.fake.0.borrow().console.clone();
        let at = self.record.writes().len();
        self.moves.borrow_mut().push((at, now, Instant::now()));
    }
}

impl DefaultEndpoints for Ears {
    fn default_id(&mut self, role: Role) -> Result<Option<String>, String> {
        self.fake.default_id(role)
    }

    fn set_default(&mut self, id: &str, role: Role) -> Result<(), String> {
        let set = self.fake.set_default(id, role);
        if self.linux && set.is_ok() {
            one_default(&mut self.fake.0.borrow_mut(), id);
            self.sinks.borrow_mut().configured = Some(id.to_owned());
        }
        self.note();
        set
    }

    fn is_configured(&mut self) -> Option<bool> {
        let configured = self.fake.0.borrow().by_itself.is_none();
        self.linux.then_some(configured)
    }

    fn clear_default(&mut self) -> Result<(), String> {
        {
            let mut fake = self.fake.0.borrow_mut();
            let mut sinks = self.sinks.borrow_mut();
            sinks.configured = None;
            fake.by_itself = Some(system_takes(&fake, &sinks));
        }
        let cleared = self.fake.clear_default();
        self.note();
        cleared
    }

    fn endpoints(&mut self) -> Result<Vec<Candidate>, String> {
        self.fake.endpoints()
    }
}

/// PipeWire keeps one default for both roles, configured from now on (S477).
fn one_default(fake: &mut Fake, id: &str) {
    fake.console = Some(id.to_owned());
    fake.multimedia = Some(id.to_owned());
    fake.by_itself = None;
}

/// The sink PipeWire takes, as measured on 1.0.5 with sinks of equal priority:
/// the configured one, the one the user had, else the first plugged in.
fn system_takes(fake: &Fake, sinks: &Sinks) -> String {
    let here = |id: &&String| fake.endpoints.iter().any(|one| one.id == **id);
    let mut his = sinks.configured.iter().chain(&sinks.had);
    let mut plugged = fake.endpoints.iter().map(|one| &one.id);
    let taken = his.find(here).or_else(|| plugged.find(|id| *id != CABLE));
    taken.map_or_else(|| CABLE.to_owned(), String::clone)
}

/// What a call of the app starts from.
#[derive(Default)]
struct Before {
    running: bool,
    /// Nothing faded.
    faded: bool,
    /// The last stream was fading, and no new one waited for its end.
    fading: bool,
    /// A stream ran, or one waited for the last one's end.
    session: bool,
    /// Whether a speaker was on.
    on: bool,
    playing: BTreeMap<String, usize>,
    settings_of: BTreeSet<String>,
}

struct World {
    app: Option<AudioAdapter<MockBackend>>,
    unmute: MasterUnmute,
    /// 0.9.4 forgets it at a quit and starts at 50.
    unmutes_to_094: f64,
    fake: Shared<Fake>,
    moves: Moves,
    sinks: Arc<SyncRefCell<Sinks>>,
    record: VolumeRecord,
    written: usize,
    sender: FakeAirPlay,
    den: Device,
    den_here: bool,
    /// Its row moved, and the app hasn't looked again since.
    den_row_moved: bool,
    /// It left before the app looked: the file has the row's old volume.
    den_row_lost: bool,
    den_sent: Option<Volume>,
    den_master: f64,
    cast: FakeCast,
    kitchen_here: bool,
    cast_sent: Option<f64>,
    cast_seen: (usize, usize),
    linux: bool,
    loses_unlooked: bool,
    /// Draws what the steps leave open, so a seed keeps its steps.
    aside: Random,
    path: PathBuf,
    dir: PathBuf,
    /// Another program holds the settings file since the launch.
    held: bool,
    file: Settings,
    disk: Book,
    book: Book,
    present: BTreeSet<String>,
    gone: BTreeMap<String, Candidate>,
    desk: &'static str,
    /// The default output as the driver lists it.
    shown: Option<String>,
    attempts: BTreeMap<String, usize>,
    /// Outputs this call started a stream on.
    taken: BTreeSet<String>,
    started: usize,
    totals: BTreeMap<String, f64>,
    /// When the last call ended: the fades' clock stands still in between.
    ended: Instant,
    /// The checks in a row that found the computer silent though it may play.
    silent: u32,
    /// The user picked another default while AudioSync held it, or it
    /// couldn't be moved: the computer plays there until the stream ends (S469).
    picked: bool,
    unwritten: bool,
    /// AudioSync tried to move the default while it couldn't write the record.
    tried: bool,
    /// The app wasn't told of a volume the user turned yet.
    untold: bool,
    launching: bool,
    /// This call read the settings file late.
    read_now: bool,
    /// The system's default went to the silent output, the last one left.
    stranded: bool,
    /// Whether the user picked a default, or a held file hid that none was.
    chosen: bool,
    /// No output was left when the way back was tried.
    nowhere: bool,
    /// Outputs another app holds.
    busy: BTreeSet<String>,
    /// Outputs whose volume can't be read for now.
    unread: BTreeSet<String>,
    /// What was set for an output went to its new ID in this call.
    renamed: bool,
    recalled: Option<KeptPreset>,
    /// This call recalled a preset.
    recalling: bool,
    /// Each step is printed.
    told: bool,
    /// An edit of the zones, with the AirPlay speaker's zone before it.
    regrouped: Option<f64>,
    fading: BTreeSet<String>,
    at: usize,
    out: Outcome,
}

fn db(gain: f64) -> f64 {
    20.0 * gain.max(1e-9).log10()
}

fn sent_gain(volume: Volume) -> f64 {
    match volume {
        Volume::Db(db) => 10_f64.powf(db / 20.0),
        Volume::Muted => 0.0,
    }
}

fn near(a: f64, b: f64, within: f64) -> bool {
    (a - b).abs() <= within
}

fn listed(output: usize) -> (&'static str, OutputKind) {
    [
        ("Speakers", OutputKind::BuiltIn),
        ("Headset", OutputKind::Usb),
        ("Desk", OutputKind::Usb),
    ][output]
}

impl World {
    fn new(random: &mut Random, dir: PathBuf) -> World {
        let loses_unlooked = LOST_IN_BOTH.contains(&random.0);
        let calls = Calls::default();
        let mut fake = Fake::new(&calls);
        let desk = Candidate {
            id: DESK.to_owned(),
            ..fake.endpoints[1].clone()
        };
        fake.endpoints.push(desk);
        let linux = random.coin();
        if linux {
            fake.by_itself = Some(SPEAKERS.to_owned());
        }
        let mut book = Book::default();
        for id in REAL {
            let level = f64::from(random.position() as f32 / 100.0);
            let dev = Dev {
                level,
                own: level,
                ..Dev::default()
            };
            book.devs.insert(id.to_owned(), dev);
        }
        let mut world = World {
            app: None,
            unmute: MasterUnmute::default(),
            unmutes_to_094: 50.0,
            fake: Shared(Arc::new(SyncRefCell::new(fake))),
            moves: Moves::default(),
            sinks: Arc::new(SyncRefCell::new(Sinks {
                configured: None,
                had: Some(SPEAKERS.to_owned()),
            })),
            record: VolumeRecord::default(),
            written: 0,
            sender: FakeAirPlay::new(),
            den: device(1, "Den", OPEN_TXT),
            den_here: true,
            den_row_moved: false,
            den_row_lost: false,
            den_sent: None,
            den_master: 1.0,
            cast: FakeCast::default(),
            kitchen_here: true,
            cast_sent: None,
            cast_seen: (0, 0),
            linux,
            loses_unlooked,
            aside: Random(random.0 ^ 0xB5AD_4ECE),
            path: dir.join(settings::FILE_NAME),
            dir,
            held: false,
            file: Settings::default(),
            disk: Book::default(),
            book,
            present: [SPEAKERS, HEADSET, DESK].map(str::to_owned).into(),
            gone: BTreeMap::new(),
            desk: DESK,
            shown: None,
            attempts: BTreeMap::new(),
            taken: BTreeSet::new(),
            started: 0,
            totals: BTreeMap::new(),
            ended: Instant::now(),
            silent: 0,
            picked: false,
            unwritten: false,
            tried: false,
            untold: false,
            launching: false,
            read_now: false,
            stranded: false,
            chosen: false,
            nowhere: false,
            busy: BTreeSet::new(),
            unread: BTreeSet::new(),
            renamed: false,
            recalled: None,
            recalling: false,
            told: false,
            regrouped: None,
            fading: BTreeSet::new(),
            at: 0,
            out: Outcome::default(),
        };
        world.launch(true);
        world
    }

    fn fault(&mut self, rule: char, why: &'static str, who: &str, louder: f64) {
        let step = self.at;
        self.out.fault.get_or_insert(Fault {
            rule,
            why,
            who: who.to_owned(),
            db: louder,
            step,
        });
    }

    fn met(&mut self, what: &'static str) {
        *self.out.met.entry(what).or_default() += 1;
    }

    fn named(&mut self, name: &'static str) {
        *self.out.named.entry(name).or_default() += 1;
    }

    fn checked(&mut self, rule: char) {
        *self.out.checks.entry(rule).or_default() += 1;
    }

    fn audio(&mut self) -> &mut MockBackend {
        self.app.as_mut().unwrap().audio_mut()
    }

    fn output(&self, index: usize) -> String {
        [SPEAKERS, HEADSET, self.desk][index].to_owned()
    }

    fn key(&self, speaker: usize) -> SpeakerKey {
        match speaker {
            0..DEN => SpeakerKey::Local(self.output(speaker)),
            DEN => SpeakerKey::AirPlay(id_of(&self.den)),
            _ => SpeakerKey::Cast(KITCHEN.to_owned()),
        }
    }

    fn console(&self) -> Option<String> {
        self.fake.0.borrow().console.clone()
    }

    fn running(&mut self) -> bool {
        self.audio().running_source().is_some()
    }

    /// The app starts over the outputs as they are, with the settings on
    /// disk; `defaults` when it can't read them, or has none yet.
    fn launch(&mut self, defaults: bool) {
        let mut audio = MockBackend::empty();
        audio.read_decibels(self.linux);
        for output in 0..DEN {
            let id = self.output(output);
            if self.present.contains(&id) {
                let (name, kind) = listed(output);
                audio.connect_output_as(&id, name, kind);
            }
        }
        audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        for (id, dev) in &self.book.devs {
            audio.set_output_level(id, dev.level as f32);
        }
        self.shown = self.console();
        if let Some(console) = &self.shown {
            audio.set_default_output(console);
        }
        self.record = audio.volume_record();
        self.written = 0;
        self.moves = Moves::default();
        if self.linux {
            audio.hold_out_default_sink();
        }
        self.launching = true;
        self.picked = false;
        self.unwritten = false;
        self.tried = false;
        self.untold = false;
        self.attempts.clear();
        self.started = 0;
        self.den_sent = None;
        self.den_master = 1.0;
        self.cast_sent = None;
        self.cast_seen = (0, 0);
        self.totals.clear();
        self.fading.clear();
        self.sender = FakeAirPlay::new();
        if self.den_here {
            self.sender.appear(&self.den);
        }
        self.cast = FakeCast::default();
        if self.kitchen_here {
            let port = audiosync_cast::discovery::DEVICE_PORT;
            self.cast.announce(KITCHEN, "Kitchen", port);
        }
        let ears = Ears {
            fake: self.fake.clone(),
            linux: self.linux,
            record: self.record.clone(),
            moves: Arc::clone(&self.moves),
            sinks: Arc::clone(&self.sinks),
        };
        let records = DefaultRecordFile(Some(self.path.clone()));
        audio.set_default_switch(Box::new(ears), Box::new(records));
        audio.set_airplay(self.sender.link(), None);
        audio.set_cast(self.cast.link());
        let file = SettingsFile::at(self.path.clone());
        let app =
            AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
        self.unmutes_to_094 = 50.0;
        self.unmute = MasterUnmute::restored(app.snapshot().master_unmute);
        self.app = Some(app);
        self.book.master_moved = false;
        let kitchen = self.key(COOKER).to_string();
        self.book.rows.remove(&kitchen);
        if defaults {
            self.forget();
        }
        self.after(&Before::default());
        if self.told {
            self.tell_state("the launch");
        }
        self.launching = false;
        self.act(|app| app.poll());
    }

    /// The user's settings are the app's own defaults, as far as it knows.
    fn forget(&mut self) {
        let master = self.audio().master_volume();
        self.book.master = master;
        self.book.master_094 = master;
        self.book.unmutes_to = master;
        self.book.rows.clear();
        self.book.zones.clear();
        self.book.presets.clear();
        for dev in self.book.devs.values_mut() {
            *dev = Dev {
                level: dev.level,
                own: dev.level,
                ..Dev::default()
            };
        }
    }

    /// The app takes in the settings file it couldn't read at its launch.
    fn read_late(&mut self) {
        self.held = false;
        let mut lowers = false;
        let disk = self.disk.clone();
        let book = &mut self.book;
        if book.master_moved {
            book.master = book.master.min(disk.master);
            book.unmutes_to = book.unmutes_to.min(disk.unmutes_to);
        } else {
            book.master = disk.master;
            book.unmutes_to = disk.unmutes_to;
        }
        book.master_094 = disk.master;
        for (id, saved) in &self.file.outputs {
            let key = SpeakerKey::Local(id.clone()).to_string();
            book.rows.insert(key, saved.volume);
        }
        for (id, saved) in &self.file.airplay {
            let key = SpeakerKey::AirPlay(id.clone()).to_string();
            book.rows.insert(key, saved.volume);
        }
        for (id, dev) in &mut book.devs {
            let was = &disk.devs[id];
            dev.kept = was.kept;
            dev.left = was.left;
            dev.older = was.older;
            match (was.owed, dev.playing) {
                (Some(owed), Some(_)) => {
                    if was.kept.is_some_and(|kept| near(kept, dev.own, 0.001)) {
                        dev.own = owed;
                    } else {
                        dev.older = Some(owed);
                    }
                }
                (owed, _) => dev.owed = owed,
            }
            // A level a kill left goes back at once where that is quieter (S525).
            // One the user set after the kill stays: the output no longer reads the saved one.
            let as_kept = dev.kept.is_some_and(|kept| near(kept, dev.level, 0.001));
            // The file holds the level from before an earlier kill.
            let owed = dev.older.or(dev.owed);
            if dev.playing.is_none()
                && as_kept
                && self.present.contains(id)
                && let Some(owed) = owed.filter(|owed| *owed < dev.level - 0.001)
            {
                (dev.owed, dev.older) = (None, None);
                lowers |= std::mem::take(&mut dev.turned);
                dev.lowered = Some(owed);
                dev.own = owed;
                dev.left = Some(owed);
            }
        }
        book.zones = disk.zones;
        book.presets = disk.presets;
        let level = self.app.as_ref().unwrap().snapshot().master_unmute;
        if let Some(level) = level {
            self.unmute.at_most(level);
        }
        if lowers {
            self.named(LATE_LOWER);
        }
    }

    /// At a launch's first listing, the levels a kill left on the outputs
    /// that are here go back, unless they were changed since.
    fn recover(&mut self) {
        if !self.launching {
            return;
        }
        for (id, dev) in &mut self.book.devs {
            if !self.present.contains(id) || dev.playing.is_some() {
                continue;
            }
            let Some(owed) = dev.owed.take() else {
                continue;
            };
            dev.turned = false;
            if dev.kept.is_some_and(|kept| near(kept, dev.level, 0.001)) {
                dev.own = owed;
                dev.playing = Some(dev.level);
                dev.recovered = !near(owed, dev.level, SAME_LEVEL);
            } else {
                dev.own = dev.level;
                dev.kept = Some(dev.level);
                dev.left = Some(dev.level);
            }
        }
    }

    fn act<T>(&mut self, call: impl FnOnce(&mut AudioAdapter<MockBackend>) -> T) -> T {
        let running = self.running();
        let on = self.speaker_on();
        let audio = self.audio();
        let playing = audio
            .playing_ids()
            .into_iter()
            .map(|id| (id.clone(), audio.driver().renderer_attempts(&id)))
            .collect();
        let settings_of = [DESK, DESK_MOVED]
            .into_iter()
            .filter(|id| audio.has_output_settings(id))
            .map(str::to_owned)
            .collect();
        let fading = !audio.retiring.is_empty() && audio.next_start.is_none();
        let session = audio.session.is_some();
        let before = Before {
            session,
            running,
            faded: audio.retiring.is_empty(),
            fading,
            on,
            playing,
            settings_of,
        };
        let idle = self.ended.elapsed();
        for entry in &mut self.audio().retiring {
            entry.since += idle;
        }
        let out = call(self.app.as_mut().unwrap());
        self.ended = Instant::now();
        self.after(&before);
        out
    }

    fn zone_of(&self, key: &str) -> f64 {
        let state = self.app.as_ref().unwrap().snapshot();
        let zone = state
            .zones
            .iter()
            .find(|zone| zone.members.iter().any(|member| member == key));
        let volume = zone.map(|zone| self.book.zones.get(&zone.id).copied());
        volume.map_or(100.0, |volume| volume.unwrap_or(100.0))
    }

    /// A speaker's own volume as the app has it, if it is listed.
    fn own_in_app(&mut self, speaker: usize) -> Option<f64> {
        let key = self.key(speaker);
        if let SpeakerKey::Local(id) = &key {
            return Some(self.audio().policy().settings(id).volume);
        }
        let state = self.app.as_ref().unwrap().snapshot();
        state.speaker(&key.to_string())?.own_volume
    }

    /// The gain what the user set gives a speaker, at `master`.
    fn total(&self, speaker: usize, master: f64) -> Option<f64> {
        let key = self.key(speaker).to_string();
        let own = *self.book.rows.get(&key)?;
        let zone = self.zone_of(&key);
        Some(match speaker {
            0..DEN => zoned_output_gain(own, zone, master),
            DEN => sent_gain(device_volume(device_level(own, zone))) * gain_for_position(master),
            _ => (own * zone / 10_000.0).min(1.0) * gain_for_position(master),
        })
    }

    fn take_preset(&mut self, preset: &KeptPreset) {
        let master = self.audio().master_volume();
        if near(master, preset.master, 1e-6) {
            self.book.master = master;
            self.book.master_094 = master;
            self.book.master_moved = true;
            if master >= 5.0 {
                self.book.unmutes_to = master;
            }
        }
        let state = self.app.as_ref().unwrap().snapshot();
        for zone in &state.zones {
            if let Some(volume) = preset.zones.get(&zone.id)
                && near(*volume, zone.volume, 1e-6)
            {
                self.book.zones.insert(zone.id.clone(), *volume);
            }
        }
    }

    /// Takes the rows, zones and master the app has now where a preset or an
    /// edit of the zones set them, none of them louder than it may be.
    fn follow_edit(&mut self) {
        self.recalling = self.recalled.is_some();
        let zones = self.app.as_ref().unwrap().snapshot().zones;
        let ids: BTreeSet<&String> = zones.iter().map(|zone| &zone.id).collect();
        self.book.zones.retain(|id, _| ids.contains(id));
        for zone in &zones {
            self.book.zones.entry(zone.id.clone()).or_insert(100.0);
        }
        let recalled = self.recalled.take();
        if let Some(preset) = &recalled {
            self.take_preset(preset);
        }
        let regrouped = self.regrouped.take();
        for speaker in 0..=COOKER {
            let key = self.key(speaker).to_string();
            let old = self.book.rows.get(&key).copied();
            let Some(own) = self.own_in_app(speaker) else {
                if speaker == DEN
                    && let (Some(from), Some(old)) = (regrouped, old)
                {
                    let to = self.zone_of(&key);
                    if to != from {
                        let own = own_joining(device_level(old, from), to);
                        self.book.rows.insert(key, own);
                    }
                }
                continue;
            };
            let Some(old) = old else {
                self.book.rows.insert(key, own);
                continue;
            };
            if near(old, own, 0.02) {
                continue;
            }
            if let Some(preset) = &recalled {
                let kept = preset.rows.get(&key);
                if preset.regrouped || kept.is_some_and(|kept| near(*kept, own, 0.02)) {
                    self.book.rows.insert(key, own);
                }
            } else if regrouped.is_some() {
                self.book.rows.insert(key.clone(), own);
                let now = self.total(speaker, self.book.master).unwrap_or(0.0);
                let full = self.book.rows.insert(key.clone(), 100.0);
                let most = self.total(speaker, self.book.master).unwrap_or(0.0);
                self.book.rows.extend(full.map(|own| (key.clone(), own)));
                let before = self.totals.get(&key).copied().unwrap_or(most);
                let heard = before.min(most);
                if now > heard + SAME_GAIN {
                    let why = "an edit of the zones makes a speaker louder";
                    self.fault('A', why, &key, db(now) - db(heard));
                } else if now < heard - SAME_GAIN {
                    let why = "an edit of the zones makes a speaker quieter";
                    self.fault('A', why, &key, db(now) - db(heard));
                } else if own > old {
                    self.named(JOINED);
                }
            }
        }
        if regrouped.is_some() {
            for preset in &mut self.book.presets {
                preset.regrouped = true;
            }
        }
    }

    /// The desk's settings followed it to its other endpoint ID (S384), all
    /// but its volume: 0.9.4 looks up the new ID only (local_volume.rs:92).
    fn follow_moved(&mut self, before: &Before) {
        self.renamed = false;
        for (from, to) in [(DESK, DESK_MOVED), (DESK_MOVED, DESK)] {
            if !before.settings_of.contains(from)
                || !self.present.contains(to)
                || self.audio().has_output_settings(from)
            {
                continue;
            }
            self.renamed = true;
            let key = |id: &str| SpeakerKey::Local(id.to_owned()).to_string();
            if let Some(row) = self.book.rows.remove(&key(from)) {
                self.book.rows.insert(key(to), row);
            }
        }
    }

    /// The outputs AudioSync took in this call play at the level the user
    /// last had there, or the one found.
    fn take_outputs(&mut self) {
        self.taken.clear();
        for id in REAL {
            let attempts = self.audio().driver().renderer_attempts(id);
            let seen = self.attempts.insert(id.to_owned(), attempts).unwrap_or(0);
            if attempts > seen {
                self.taken.insert(id.to_owned());
            }
            let dev = self.book.devs.get_mut(id).unwrap();
            if attempts > seen && self.busy.contains(id) {
                *self.out.met.entry("a start is refused").or_default() += 1;
            }
            if attempts > seen && self.unread.contains(id) {
                let what = "a start is refused with a level that can't be read";
                *self.out.met.entry(what).or_default() += 1;
                continue;
            }
            if attempts == seen || dev.playing.is_some() {
                continue;
            }
            let unslid = std::mem::take(&mut dev.unslid);
            dev.slid = None;
            let found = dev.lowered.unwrap_or(dev.level);
            let unchanged = dev.left.is_some_and(|left| near(left, found, 0.001));
            let level = dev.kept.filter(|_| unchanged).unwrap_or(found);
            let as_left = dev.kept.is_some_and(|kept| near(kept, found, 0.001));
            dev.own = match dev.owed.take() {
                Some(owed) if as_left => owed,
                Some(owed) => {
                    dev.older.get_or_insert(owed);
                    found
                }
                None => found,
            };
            dev.kept = Some(level);
            dev.playing = Some(level);
            dev.overdue = 0;
            if unslid {
                self.met("an output plays, back at the level from before a System slider move");
            }
        }
    }

    fn enabled(&mut self) -> BTreeSet<String> {
        let ids = self.audio().policy().enabled_ids();
        ids.into_iter().map(str::to_owned).collect()
    }

    /// Whether a speaker is on that 0.9.4 silenced the computer for: a
    /// connected output, or any network speaker.
    fn speaker_on(&mut self) -> bool {
        let enabled = self.enabled();
        enabled.iter().any(|id| self.present.contains(id))
            || !self.audio().enabled_airplay().is_empty()
            || self.audio().cast_enabled().is_some()
    }

    fn after(&mut self, before: &Before) {
        self.read_now = self.app.as_mut().unwrap().take_view_restored();
        if self.read_now {
            self.read_late();
        }
        self.recover();
        self.follow_moved(before);
        self.follow_edit();
        self.take_outputs();
        let running = self.running();
        let on = self.speaker_on();
        if running && !before.running {
            self.silent = 0;
            // One started while the last fades keeps the user's pick (S469).
            if !before.fading && self.audio().retiring.is_empty() {
                self.picked = false;
                self.unwritten = false;
                self.tried = false;
            }
        }
        self.tried |= self.held && self.audio().default_switch.holds_out_default();
        self.replay(before, running);
        self.check_original(running, on);
        let quiet = before.faded && before.playing.is_empty();
        self.check_devices(running, before.session, quiet);
        self.check_locals();
        self.check_airplay();
        self.check_cast();
        self.settle();
    }

    /// Every volume write and default move of the call, in order.
    fn replay(&mut self, before: &Before, running: bool) {
        let writes = self.record.writes();
        let moves = std::mem::take(&mut *self.moves.borrow_mut());
        let looks = self.looks(&moves);
        let mut moves = moves.into_iter().peekable();
        let first = self.written;
        self.written = writes.len();
        let mut console = self.shown.clone();
        for at in first..=writes.len() {
            while let Some((_, to, _)) = moves.next_if(|(after, ..)| *after <= at) {
                console = to;
                let Some(id) = console.clone().filter(|id| id != CABLE) else {
                    continue;
                };
                self.original_at(&id);
                if looks {
                    self.named(LOOKED);
                } else if before.running
                    && running
                    && before.on
                    && !self.picked
                    && self.speaker_on()
                {
                    let why = "the computer plays for a moment while a speaker is on";
                    self.fault('C', why, &id, f64::INFINITY);
                }
            }
            let Some(write) = writes.get(at) else {
                break;
            };
            let id = write.id().to_owned();
            let VolumeWrite::Level { level, .. } = write else {
                self.fault('A', "the computer's mute is written", &id, 0.0);
                continue;
            };
            let level = f64::from(*level);
            let unheard = self.busy.contains(&id) && !self.audio().playing_ids().contains(&id);
            let Some(dev) = self.book.devs.get_mut(&id) else {
                self.fault('A', "the silent output's volume is written", &id, 0.0);
                continue;
            };
            dev.level = level;
            let last = dev.last.is_some_and(|last| near(level, last, 0.001));
            let unstarted = last && unheard;
            if unstarted {
                dev.playing = Some(level);
            }
            let replaces = dev
                .older
                .take_if(|older| near(level, *older, SAME_LEVEL))
                .is_some_and(|older| !near(older, dev.own, SAME_LEVEL));
            if replaces {
                dev.own = level;
            }
            dev.put |= near(level, dev.own, SAME_LEVEL);
            let copy = dev.playing.unwrap_or(dev.own);
            if replaces {
                self.named(OLDER);
            }
            if unstarted {
                self.named(BUSY_LEVEL);
            }
            self.checked('B');
            let started = before.playing.get(&id).copied();
            let audio = self.audio();
            let plays_on = started == Some(audio.driver().renderer_attempts(&id))
                && audio.playing_ids().contains(&id);
            let fading = !audio.retiring.is_empty();
            let fades = fading && self.fading.contains(&id);
            if (plays_on || fades) && level > copy + SAME_LEVEL {
                let why = if fades {
                    "a level goes back while the speaker still fades"
                } else {
                    "a level above the user's is written while the speaker plays"
                };
                self.fault('B', why, &id, db(level) - db(copy));
            }
            if console.as_ref() == Some(&id) {
                self.original_at(&id);
            }
        }
    }

    /// Whether a late read put the default back only to move it away again:
    /// it ends on the silent output, where 0.9.4 leaves it.
    fn looks(&mut self, moves: &[(usize, Option<String>, Instant)]) -> bool {
        let silent = Some(CABLE.to_owned());
        let looks = self.read_now
            && self.shown == silent
            && moves.len() > 1
            && moves.last().is_some_and(|(_, to, _)| *to == silent);
        if looks {
            for pair in moves.windows(2) {
                if pair[0].1 != silent {
                    let looked = pair[1].2 - pair[0].2;
                    self.out.looked = self.out.looked.max(looked);
                }
            }
        }
        looks
    }

    /// The computer's own sound is on output `id` at the level it has now.
    fn original_at(&mut self, id: &str) {
        let Some(dev) = self.book.devs.get(id).cloned() else {
            return;
        };
        self.checked('B');
        let own = match dev.playing {
            Some(level) if self.picked => level.max(dev.own),
            _ => dev.own,
        };
        let ended = !self.running() || !self.enabled().contains(id);
        let fades = ended && !self.audio().retiring.is_empty();
        if dev.level > own + SAME_LEVEL {
            // The found level waits for the last fade (0.9.4 device_volume.rs:354).
            if fades
                && dev
                    .playing
                    .is_some_and(|level| near(dev.level, level, SAME_LEVEL))
            {
                self.named(FADES);
                return;
            }
            if self.launching {
                self.named(AFTER_KILL);
                return;
            }
            let why = "the computer is louder than the user left it";
            self.fault('B', why, id, db(dev.level) - db(own));
        }
    }

    fn silent_on_cable(&self) -> bool {
        self.console().as_deref() == Some(CABLE)
    }

    fn check_original(&mut self, running: bool, on: bool) {
        self.checked('C');
        let console = self.console().filter(|id| id != CABLE);
        if let Some(id) = &console {
            // None picked is left to the system again (S477, 24e3f5207).
            if self.linux && !self.chosen {
                self.checked('C');
                if self.fake.0.borrow().by_itself.is_none() {
                    let why = "a default none picked is written, not left to the system";
                    self.fault('C', why, id, 0.0);
                }
            }
            self.original_at(id);
        }
        if !running {
            self.nowhere = false;
            return;
        }
        self.checked('D');
        let faded = self.audio().retiring.is_empty();
        self.silent = match console {
            None if faded && !self.present.is_empty() => self.silent + 1,
            _ => 0,
        };
        // 0.9.4 tries the way back once, then keeps `State::Fallback`.
        self.nowhere = self.silent_on_cable() && (self.nowhere || self.present.is_empty());
        if !on {
            if self.silent > SOON && self.held {
                self.named(STUCK);
            } else if self.silent > SOON && self.nowhere {
                self.named(NOWHERE);
            } else if self.silent > SOON {
                let why = "the computer is silent though no speaker that is on is plugged in";
                self.fault('C', why, "the computer", 0.0);
            }
            return;
        }
        let Some(id) = console else {
            self.picked = false;
            return;
        };
        if self.picked {
            self.named(if self.unwritten { UNWRITTEN } else { PICKED });
        } else if self.held || self.tried {
            self.unmoved();
        } else {
            let why = "the computer plays though a speaker is on";
            self.fault('C', why, &id, f64::INFINITY);
        }
    }

    fn unmoved(&mut self) {
        self.picked = true;
        self.unwritten = true;
        self.named(UNWRITTEN);
    }

    fn check_devices(&mut self, running: bool, session: bool, quiet: bool) {
        let enabled = self.enabled();
        let faded = self.audio().retiring.is_empty();
        let console = self.console();
        for id in REAL {
            if !self.present.contains(id) || self.unread.contains(id) {
                continue;
            }
            let read = self.audio().driver_mut().endpoint_volume(id);
            let level = f64::from(read.unwrap().level);
            let dev = self.book.devs.get_mut(id).unwrap();
            dev.level = level;
            dev.lowered = None;
            let recovered = std::mem::take(&mut dev.recovered);
            let alone = console.as_deref() == Some(id);
            let taken = self.picked && alone;
            let ended = !(running && enabled.contains(id));
            let ends = ended && faded;
            // S472: at each stop the level found goes back, whatever was set since,
            // and the next start sets that one (0.9.4 local_volume.rs:117, :93).
            let mut found_back = false;
            let mut lost = false;
            // 0.9.4 lets go of it once nothing fades, before a stream that waited
            // for that starts, or takes it again (device_volume.rs:354, :368).
            let waited = std::mem::take(&mut dev.stopping) && !session && faded;
            let put = std::mem::take(&mut dev.put);
            let goes_back = ended && faded || (put || waited) && !self.taken.contains(id);
            // One another app holds never played, so it is let go at once where
            // nothing fades, and the next start reads its level anew (S472).
            let goes_back = goes_back || ended && quiet && self.busy.contains(id);
            // One that another app holds goes back to what it read when it was
            // last switched on (0.9.4 local_volume.rs:87).
            let held_back = ended
                && self.busy.contains(id)
                && dev
                    .playing
                    .is_some_and(|last| !near(level, last, SAME_LEVEL))
                && dev
                    .there
                    .is_some_and(|there| near(level, there, SAME_LEVEL));
            if held_back {
                dev.own = level;
            }
            let goes_back = goes_back || held_back;
            if dev.playing.is_some() && goes_back && near(level, dev.own, SAME_LEVEL) {
                let there = dev.there.take();
                found_back = there.is_some_and(|there| dev.own > there + SAME_LEVEL);
                dev.playing = None;
                dev.left = Some(dev.own);
                if let Some(kept) = dev.unlooked.take() {
                    dev.kept = Some(kept);
                    lost = true;
                }
            }
            let (wanted, spare) = match dev.playing {
                None => (dev.own, dev.own),
                Some(level) if taken => (level, dev.own),
                Some(level) if alone && ended && !faded => (dev.own, level),
                Some(_) if alone => (dev.own, dev.own),
                Some(level) => (level, level),
            };
            let spare = dev.there.filter(|_| ends).unwrap_or(spare);
            let set_since = dev.there.filter(|_| ended && dev.playing.is_some());
            if set_since.is_some_and(|there| level > there + SAME_LEVEL) {
                found_back |= near(level, dev.own, SAME_LEVEL);
            }
            dev.stopping = dev.playing.is_some() && ended && !faded;
            let late = dev.playing.is_some() && ends;
            dev.overdue = if late { dev.overdue + 1 } else { 0 };
            let overdue = dev.overdue > 12;
            let recovered = recovered && near(level, dev.own, SAME_LEVEL);
            self.checked('A');
            if lost {
                self.named(UNLOOKED);
            }
            if held_back {
                self.named(HELD_BACK);
            }
            if found_back {
                self.met(FOUND_BACK);
            }
            // The stream starts after the launch's first look, and its level with it.
            if recovered {
                self.named(KILLED);
            } else if overdue {
                let why = "the level found on an output isn't put back";
                self.fault('A', why, id, db(level) - db(wanted));
            } else if !near(level, wanted, SAME_LEVEL) && !near(level, spare, SAME_LEVEL) {
                let why = "an output has a volume the user didn't set";
                self.fault('A', why, id, db(level) - db(wanted));
            }
        }
    }

    fn check_locals(&mut self) {
        let starts = self.audio().driver().start_gains().to_vec();
        let first = std::mem::replace(&mut self.started, starts.len());
        let given = std::mem::take(&mut *self.audio().gains_given.borrow_mut());
        for speaker in 0..DEN {
            let id = self.output(speaker);
            let key = SpeakerKey::Local(id.clone()).to_string();
            let Some(wanted) = self.total(speaker, self.book.master) else {
                continue;
            };
            let most = self.totals.insert(key.clone(), wanted);
            let most = most.unwrap_or(0.0).max(wanted);
            let given = given.iter().filter(|(of, _)| *of == id && self.read_now);
            let peak = given.map(|(_, gain)| f64::from(*gain)).fold(0.0, f64::max);
            if peak > most + SAME_GAIN {
                let why = "a speaker is louder for a moment while a late file is read";
                self.fault('B', why, &key, db(peak) - db(most));
            }
            for (_, gain) in starts[first..].iter().filter(|(of, _)| *of == id) {
                let gain = f64::from(*gain);
                let own = self.book.rows[&key];
                let unzoned = zoned_output_gain(own, 100.0, self.book.master);
                if gain > most + SAME_GAIN && self.renamed && near(gain, unzoned, SAME_GAIN) {
                    self.named(MOVED_START);
                } else if gain > most + SAME_GAIN {
                    let louder = db(gain) - db(most);
                    self.fault('A', "a speaker starts too loud", &key, louder);
                }
            }
            if !self.present.contains(&id) {
                continue;
            }
            let Some(params) = self.audio().playing_params(&id) else {
                continue;
            };
            let gain = f64::from(params.gain);
            self.checked('A');
            if !near(gain, wanted, SAME_GAIN) {
                let why = if gain > wanted {
                    "a speaker plays louder than row, zone and Master"
                } else {
                    "a speaker plays quieter than row, zone and Master"
                };
                self.fault('A', why, &key, db(gain) - db(wanted));
            }
            self.checked('D');
            let dev = &self.book.devs[&id];
            let master = self.book.master_094.max(self.book.master);
            let old = dev.playing.unwrap_or(dev.own) * self.total(speaker, master).unwrap();
            let now = dev.level * gain;
            if now > old + SAME_LEVEL {
                let why = "a speaker plays louder than 0.9.4 had it";
                self.fault('D', why, &key, db(now) - db(old));
            }
        }
    }

    fn check_airplay(&mut self) {
        let den = id_of(&self.den);
        let key = self.key(DEN).to_string();
        let wanted = self.total(DEN, self.book.master);
        let old = self.totals.get(&key).copied().unwrap_or(0.0);
        let row_before = self.den_sent;
        for call in self.sender.take_calls() {
            match call {
                Call::Add { id, volume, .. } | Call::Volume(id, volume) if id == den => {
                    self.den_sent = Some(volume);
                }
                Call::Remove(id) if id == den => {
                    self.den_sent = None;
                }
                Call::MasterGain(gain) => self.den_master = gain,
                _ => {}
            }
            if let (Some(sent), Some(wanted)) = (self.den_sent, wanted) {
                let most = old.max(wanted);
                let now = sent_gain(sent) * self.den_master;
                self.checked('B');
                if now > most + SAME_GAIN && self.recalling && self.den_sent == row_before {
                    self.named(RECALLED);
                } else if now > most + SAME_GAIN {
                    let why = "an AirPlay speaker is louder for a moment in a change";
                    self.fault('B', why, &key, db(now) - db(most));
                }
            }
        }
        let Some(wanted) = wanted else {
            return;
        };
        self.totals.insert(key.clone(), wanted);
        if let Some(sent) = self.den_sent {
            let now = sent_gain(sent) * self.den_master;
            self.checked('A');
            self.checked('D');
            if !near(now, wanted, SAME_GAIN) {
                let why = "an AirPlay speaker isn't at row, zone and Master";
                self.fault('A', why, &key, db(now) - db(wanted));
            }
        }
    }

    fn check_cast(&mut self) {
        let key = self.key(COOKER).to_string();
        let fresh: Vec<f64> = {
            let state = self.cast.state();
            let started = state.start_levels.iter().skip(self.cast_seen.0).flatten();
            let set = state.volumes.iter().skip(self.cast_seen.1);
            let fresh = started.chain(set).copied().collect();
            if state.start_levels.len() > self.cast_seen.0 {
                self.cast_sent = state.start_levels.last().copied().flatten();
            }
            if state.volumes.len() > self.cast_seen.1 {
                self.cast_sent = state.volumes.last().copied();
            }
            self.cast_seen = (state.start_levels.len(), state.volumes.len());
            fresh
        };
        let wanted = self.total(COOKER, self.book.master);
        if let Some(wanted) = wanted {
            let most = self.totals.insert(key.clone(), wanted);
            let most = most.unwrap_or(0.0).max(wanted);
            let master = gain_for_position(self.book.master);
            let read_now = self.read_now;
            for sent in fresh.into_iter().filter(|_| read_now) {
                self.checked('B');
                if sent * master > most + 0.006 {
                    let why = "a Cast speaker is louder for a moment while a late file is read";
                    self.fault('B', why, &key, db(sent * master) - db(most));
                }
            }
        }
        if self.audio().cast_enabled().is_none() || !self.running() {
            if self.cast_sent.is_some() {
                // A volume the device never answered is forgotten (C70).
                self.book.rows.remove(&key);
            }
            self.cast_sent = None;
            return;
        }
        let master = gain_for_position(self.book.master);
        let gain = self.audio().cast.as_ref().map(CastSpeakers::stream_gain);
        self.checked('A');
        if let Some(gain) = gain
            && !near(gain, master, SAME_GAIN)
        {
            let why = "a Cast speaker isn't at Master";
            self.fault('A', why, &key, db(gain) - db(master));
        }
        if let (Some(sent), Some(wanted)) = (self.cast_sent, wanted) {
            self.checked('D');
            let now = sent * master;
            if !near(now, wanted, 0.006) {
                let why = "a Cast speaker isn't at row and zone";
                self.fault('A', why, &key, db(now) - db(wanted));
            }
        }
    }

    /// What the windows and the system do once the call is over.
    fn settle(&mut self) {
        let master = self.audio().master_volume();
        if !near(master, self.book.master, 1e-6) {
            let louder = db(gain_for_position(master)) - db(gain_for_position(self.book.master));
            self.fault('A', "Master isn't where the user set it", "Master", louder);
        }
        self.unmute.moved(master);
        if master >= 5.0 {
            self.unmutes_to_094 = master;
        }
        let level = self.unmute.unmute_to();
        self.app.as_mut().unwrap().keep_master_unmute(level);
        if self.audio().retiring.is_empty() {
            self.fading.clear();
        }
        let playing = self.audio().playing_ids();
        self.fading.extend(playing);
        self.show_default();
    }

    /// The driver lists the default the system has now.
    fn show_default(&mut self) {
        let console = self.console();
        if console != self.shown {
            if let Some(console) = &console {
                self.audio().set_default_output(console);
            }
            self.shown = console;
        }
    }

    /// The system's default moves by itself to an output that is still here.
    fn default_leaves(&mut self, id: &str) {
        let here = REAL.into_iter().find(|id| self.present.contains(*id));
        let next = if self.linux {
            system_takes(&self.fake.0.borrow(), &self.sinks.borrow())
        } else {
            here.unwrap_or(CABLE).to_owned()
        };
        self.stranded = next == CABLE && self.console().as_deref() == Some(id);
        let mut fake = self.fake.0.borrow_mut();
        let fake = &mut *fake;
        for role in [&mut fake.console, &mut fake.multimedia, &mut fake.by_itself] {
            if role.as_deref() == Some(id) {
                *role = Some(next.clone());
            }
        }
    }

    fn write_down(&mut self) {
        self.file = SettingsFile::at(self.path.clone()).load().0;
        self.disk = self.book.clone();
        self.forget_row();
        for dev in self.disk.devs.values_mut() {
            dev.overdue = 0;
            (dev.put, dev.stopping) = (false, false);
            let Some(level) = dev.playing.take() else {
                continue;
            };
            let waits = !near(level, dev.level, 0.001) && near(dev.own, dev.level, 0.001);
            if !waits {
                dev.owed = Some(dev.own);
                dev.own = dev.level;
            }
        }
    }

    /// A speaker that isn't listed has no row to save, so the file keeps the
    /// one from the last look (0.9.4 view.rs:473, every half second).
    fn forget_row(&mut self) {
        if !std::mem::take(&mut self.den_row_lost) {
            return;
        }
        let id = id_of(&self.den);
        let saved = self.file.airplay.get(&id).map(|saved| saved.volume);
        let key = SpeakerKey::AirPlay(id).to_string();
        if saved == self.disk.rows.get(&key).copied() {
            return;
        }
        self.disk.rows.remove(&key);
        self.disk.rows.extend(saved.map(|saved| (key, saved)));
        self.named(ROW_LOST);
    }

    /// The app reads every followed output again when the outputs or the
    /// default change, and notes what plays there (0.9.4 device_volume.rs:234, :276).
    fn read_again(&mut self) {
        let enabled = self.enabled();
        for (id, dev) in &mut self.book.devs {
            let plays = dev
                .playing
                .is_some_and(|level| near(level, dev.level, 0.001));
            if plays && enabled.contains(id) && self.present.contains(id) {
                dev.kept = Some(dev.level);
            }
        }
    }

    fn relaunch(&mut self, held: bool) {
        let saved = self.path.exists();
        self.held = held && saved;
        self.chosen |= self.held;
        if self.held {
            std::fs::rename(&self.path, self.dir.join("held")).expect("moved away");
            std::fs::create_dir(&self.path).expect("a folder stands in its place");
        }
        self.book = self.disk.clone();
        self.busy.clear();
        self.unread.clear();
        self.launch(self.held || !saved);
    }

    fn free_file(&mut self) {
        if !self.held {
            return;
        }
        std::fs::remove_dir(&self.path).expect("the folder is removed");
        std::fs::rename(self.dir.join("held"), &self.path).expect("moved back");
        for _ in 0..2 * KEEP_ASIDE_RETRY_POLLS {
            if self.held {
                self.act(|app| app.poll());
            }
        }
        assert!(!self.held, "the settings are read");
    }

    fn wait(&mut self, span: u64) {
        self.audio().driver().hold_fades(false);
        for polls in 1..=span / POLL {
            for entry in &mut self.audio().retiring {
                entry.since -= Duration::from_millis(POLL);
            }
            self.audio().hold_ui_loop(Duration::from_millis(POLL));
            if polls % 6 == 0 {
                self.audio().default_checked = None;
            }
            self.act(|app| app.follow_volumes());
            self.act(|app| app.follow_outputs());
            self.act(|app| app.poll());
        }
    }

    fn move_master(&mut self, to: f64) {
        self.book.master = to;
        self.book.master_094 = to;
        self.book.master_moved = true;
        if to >= 5.0 {
            self.book.unmutes_to = to;
            self.unmutes_to_094 = to;
        }
        self.act(|app| Backend::set_master_volume(app, to));
    }

    fn mute(&mut self) {
        let master = self.audio().master_volume();
        self.unmute.muting(master);
        if master >= 0.5 {
            self.book.unmutes_to = master;
            self.move_master(0.0);
            return;
        }
        let to = self.unmute.unmute_to();
        let most = self.book.unmutes_to;
        self.checked('A');
        if to > most + 1e-6 && to <= self.unmutes_to_094 {
            self.named(UNMUTES);
        } else if to > most + 1e-6 {
            let louder = db(gain_for_position(to)) - db(gain_for_position(most));
            let why = "Master unmutes to more than the user had";
            self.fault('A', why, "Master", louder);
        }
        self.move_master(to);
    }

    fn move_row(&mut self, speaker: usize, to: f64) {
        let key = self.key(speaker).to_string();
        // A speaker that isn't listed has no row to move.
        let state = self.app.as_ref().unwrap().snapshot();
        if !state.speakers.iter().any(|row| row.id == key) {
            return;
        }
        self.den_row_moved |= speaker == DEN && self.den_here;
        let zone = self.zone_of(&key);
        if speaker < DEN {
            self.book.rows.insert(key.clone(), to);
        } else if zone > 0.0 {
            self.book.rows.insert(key.clone(), to * 100.0 / zone);
        }
        self.act(|app| app.set_speaker_volume(&key, to));
    }

    fn turn_device(&mut self, output: usize, level: f64, told: bool) {
        let id = if output < DEN {
            self.output(output)
        } else {
            self.console().unwrap_or_else(|| SPEAKERS.to_owned())
        };
        if !self.present.contains(&id) {
            return;
        }
        let alone = self.console().as_ref() == Some(&id);
        let ended = !self.running() || !self.enabled().contains(&id);
        let level = level as f32;
        let off = self.book.devs[&id].playing.is_none();
        // Off, only the computer's own output and the default are still
        // followed (0.9.4 device_volume.rs:100), so the app keeps the old level.
        let heard = self.enabled().contains(&id) || id == SPEAKERS || alone;
        let slid = off
            && !alone
            && self.aside.coin()
            && self.audio().set_device_volume(&id, f64::from(level));
        if slid {
            self.written = self.record.writes().len();
            self.met("the System slider moves an output that is off");
        } else {
            self.audio().set_output_level(&id, level);
            self.unread.remove(&id);
        }
        let level = f64::from(level);
        let dev = self.book.devs.get_mut(&id).unwrap();
        dev.before = Some(dev.level);
        dev.slid = slid.then_some(dev.level);
        dev.unslid = false;
        dev.level = level;
        dev.turned |= self.held;
        if dev.playing.is_some() {
            dev.playing = Some(level);
            if heard && self.loses_unlooked && !ended {
                dev.unlooked = dev.unlooked.or(dev.kept);
            }
            if heard {
                dev.kept = Some(level);
            }
            dev.last = Some(level);
            if alone && !self.picked && !ended {
                dev.own = level;
            } else if alone || ended {
                // The level from before Start goes over it once nothing fades
                // (0.9.4 device_volume.rs:368).
                dev.there = Some(level);
            }
        } else {
            dev.own = level;
        }
        self.untold = !told;
        if told {
            self.act(|app| app.follow_volumes());
        }
    }

    fn unplug(&mut self, output: usize) {
        let id = self.output(output);
        if !self.present.remove(&id) {
            return;
        }
        self.audio().disconnect_output(&id);
        {
            let mut fake = self.fake.0.borrow_mut();
            let at = fake.endpoints.iter().position(|one| one.id == id);
            let endpoint = fake.endpoints.remove(at.unwrap());
            self.gone.insert(id.clone(), endpoint);
        }
        self.default_leaves(&id);
        self.show_default();
        self.read_again();
        self.act(|app| app.follow_outputs());
        self.act(|app| app.poll());
    }

    fn plug(&mut self, output: usize, moved: bool) {
        let old = self.output(output);
        if self.present.contains(&old) {
            return;
        }
        if output == 2 && moved {
            self.desk = if self.desk == DESK { DESK_MOVED } else { DESK };
            self.met(if self.desk == DESK {
                "the desk moves back to its first port"
            } else {
                "the desk moves to its other port"
            });
        }
        let id = self.output(output);
        let mut endpoint = self.gone.remove(&old).expect("it was unplugged");
        endpoint.id.clone_from(&id);
        self.fake.0.borrow_mut().endpoints.push(endpoint);
        self.present.insert(id.clone());
        let (name, kind) = listed(output);
        self.audio().connect_output_as(&id, name, kind);
        self.back_at_an_earlier_level(&id);
        let stranded = std::mem::take(&mut self.stranded);
        if self.linux {
            {
                let mut fake = self.fake.0.borrow_mut();
                let taken = system_takes(&fake, &self.sinks.borrow());
                fake.by_itself = fake.by_itself.is_some().then(|| taken.clone());
                fake.console = Some(taken.clone());
                fake.multimedia = Some(taken);
            }
            if self.console() != self.shown {
                self.show_default();
                self.picked |= self.running() || !self.audio().retiring.is_empty();
            }
        } else if stranded && self.console().as_deref() == Some(CABLE) {
            {
                let mut fake = self.fake.0.borrow_mut();
                fake.console = Some(id.clone());
                fake.multimedia = Some(id);
            }
            self.show_default();
            // 0.9.4 leaves a default changed outside AudioSync where it is.
            self.picked |= self.running() || !self.audio().retiring.is_empty();
        }
        self.read_again();
        self.act(|app| app.poll());
    }

    /// Half of the outputs plugged in come back at a level from before.
    fn back_at_an_earlier_level(&mut self, id: &str) {
        self.met("an output is plugged in again");
        if self.unread.remove(id) {
            let level = self.book.devs[id].level as f32;
            self.audio().set_output_level(id, level);
        }
        if self.aside.coin() {
            return;
        }
        let dev = &self.book.devs[id];
        let (why, back) = [
            ("back at the level from before the start", Some(dev.own)),
            ("back at the level it last played at", dev.last.or(dev.kept)),
            ("back at the level a stop left", dev.left),
            ("back at the level before the last one set", dev.before),
        ][self.aside.index(4)];
        let Some(back) = back.filter(|back| !near(*back, dev.level, 0.001)) else {
            return;
        };
        self.met(why);
        self.audio().set_output_level(id, back as f32);
        let back = f64::from(back as f32);
        let dev = self.book.devs.get_mut(id).unwrap();
        dev.unslid = dev.slid.is_some_and(|slid| near(slid, back, 0.001));
        let louder = dev.playing.is_some_and(|level| back > level + SAME_LEVEL);
        dev.level = back;
        // It counts as turned in the system, as a level reported while it plays (S472).
        if dev.playing.is_some() {
            dev.playing = Some(back);
            dev.kept = Some(back);
        } else {
            dev.own = back;
        }
        if louder {
            self.met("back louder than the user had it while it played");
        }
    }

    fn pick_default(&mut self, output: usize) {
        let id = self.output(output);
        if !self.present.contains(&id) {
            return;
        }
        self.chosen = true;
        let held_out = self.running() || !self.audio().retiring.is_empty();
        if held_out && self.console().as_deref() == Some(CABLE) {
            self.picked = true;
            self.unwritten = false;
        }
        {
            let mut fake = self.fake.0.borrow_mut();
            fake.console = Some(id.clone());
            fake.multimedia = Some(id.clone());
            fake.by_itself = None;
            let mut sinks = self.sinks.borrow_mut();
            sinks.configured = Some(id.clone());
            sinks.had = Some(id.clone());
        }
        if self.console() != self.shown {
            self.read_again();
        }
        self.show_default();
        self.act(|app| app.follow_outputs());
    }

    fn network_plays(&mut self, speaker: usize) {
        if !self.running() {
            return;
        }
        if speaker == DEN {
            if self.den_here && self.den_sent.is_some() {
                self.sender.state(&self.den, SpeakerState::Playing);
                self.act(|app| app.poll());
            }
            return;
        }
        let attempt = self.cast.state().next;
        if !self.kitchen_here || attempt == 0 || self.audio().cast_enabled().is_none() {
            return;
        }
        self.cast.report(HostEvent::Session {
            attempt: AttemptId(attempt),
            device: cast_id(KITCHEN),
            event: SessionEvent::Playing,
        });
        self.act(|app| app.poll());
    }

    fn goes_away(&mut self, speaker: usize, away: bool) {
        if speaker == DEN && away == self.den_here {
            self.den_here = !away;
            self.den_row_lost = away && self.den_row_moved;
            if away {
                self.sender.state(&self.den, SpeakerState::Unannounced);
                self.sender.gone(&self.den);
            } else {
                self.sender.appear(&self.den);
            }
        } else if speaker != DEN && away == self.kitchen_here {
            self.kitchen_here = !away;
            if away {
                self.cast.withdraw(KITCHEN, "Kitchen");
            } else {
                let port = audiosync_cast::discovery::DEVICE_PORT;
                self.cast.announce(KITCHEN, "Kitchen", port);
            }
        }
        self.act(|app| app.poll());
    }

    fn save_preset(&mut self) {
        let state = self.app.as_ref().unwrap().snapshot();
        let mut rows = BTreeMap::new();
        for speaker in 0..=COOKER {
            let key = self.key(speaker).to_string();
            let on = state.speaker(&key).is_some_and(|speaker| speaker.enabled);
            if let Some(row) = self.book.rows.get(&key).filter(|_| on) {
                rows.insert(key, *row);
            }
        }
        if self.act(|app| app.save_preset("Kept").is_err()) {
            return;
        }
        let state = self.app.as_ref().unwrap().snapshot();
        let id = state.presets.last().expect("it was saved").id.clone();
        self.book.presets.push(KeptPreset {
            id,
            master: self.book.master,
            zones: self.book.zones.clone(),
            rows,
            regrouped: false,
        });
    }

    fn zone_id(&self) -> Option<String> {
        let state = self.app.as_ref().unwrap().snapshot();
        state.zones.first().map(|zone| zone.id.clone())
    }

    fn regroup(&mut self, edit: impl FnOnce(&mut AudioAdapter<MockBackend>)) {
        let den = self.key(DEN).to_string();
        self.regrouped = Some(self.zone_of(&den));
        self.act(edit);
    }

    fn quit(&mut self, held: bool) {
        self.free_file();
        self.audio().driver().hold_fades(false);
        // The app's own quit saves before it shuts down.
        self.act(|app| app.save_settings());
        self.act(|app| app.shut_down());
        self.write_down();
        self.app = None;
        self.relaunch(held);
    }

    /// The app ends without putting anything back: what it does as it is
    /// dropped here is undone.
    fn kill(&mut self, held: bool) {
        self.free_file();
        self.act(|app| app.poll());
        self.write_down();
        let file = std::fs::read(&self.path).ok();
        let by_itself = self.fake.0.borrow().by_itself.clone();
        let configured = self.sinks.borrow().configured.clone();
        let (console, multimedia) = {
            let fake = self.fake.0.borrow();
            (fake.console.clone(), fake.multimedia.clone())
        };
        self.app = None;
        {
            let mut fake = self.fake.0.borrow_mut();
            fake.console = console;
            fake.multimedia = multimedia;
            fake.by_itself = by_itself;
            self.sinks.borrow_mut().configured = configured;
        }
        match file {
            Some(file) => std::fs::write(&self.path, file).expect("as the kill left it"),
            None => drop(std::fs::remove_file(&self.path)),
        }
        self.relaunch(held);
    }

    /// What the settings file holds of the outputs' volumes, and whether the
    /// app can read it.
    fn tell_file(&self) {
        let held = self.dir.join("held");
        let path = if self.held { &held } else { &self.path };
        if path.is_file() {
            let volumes = SettingsFile::at(path.clone()).load().0.local_volumes;
            println!("  FILE held {}, {volumes:?}", self.held);
        }
    }

    fn tell_state(&mut self, step: &str) {
        let console = self.console().unwrap_or_default();
        let (running, on) = (self.running(), self.speaker_on());
        let audio = self.audio();
        let (alone, fades) = (audio.own_output_plays, audio.retiring.len());
        let (holds, moved) = (
            audio.default_switch.holds_out_default(),
            audio.default_switch.engaged(),
        );
        let playing = audio.playing_ids();
        let levels = REAL.map(|id| {
            let read = audio.driver_mut().endpoint_volume(id);
            read.map_or(-1.0, |volume| volume.level)
        });
        println!(
            "  TRACE {step}: default {console}, running {running}, on {on}, alone {alone}, \
             fades {fades}, holds {holds}, engaged {moved}, playing {playing:?}, \
             picked {}, held {}, levels {levels:?}",
            self.picked, self.held
        );
        for output in 0..DEN {
            println!("    {:?}", self.book.devs[&self.output(output)]);
        }
    }

    fn take(&mut self, step: Step) {
        let here = self.present.len();
        // The system tells of a volume at once, sooner than the next click.
        if self.untold && !matches!(step, Step::Wait(_) | Step::NetworkPlays(_)) {
            self.untold = false;
            self.act(|app| app.follow_volumes());
        }
        match step {
            Step::Start => self.act(|app| app.set_running(true)),
            Step::Stop => self.act(|app| app.set_running(false)),
            Step::Quit { held } => self.quit(held),
            Step::Kill { held } => self.kill(held),
            Step::ReadFile => self.free_file(),
            Step::Master(to) => self.move_master(to),
            Step::Mute => self.mute(),
            Step::Row(speaker, to) => self.move_row(speaker, to),
            Step::NewZone(speaker) => {
                let key = self.key(speaker).to_string();
                if self.zone_id().is_none() {
                    self.regroup(|app| app.new_zone_with(&key, "Upstairs"));
                }
            }
            Step::JoinZone(speaker) => {
                let key = self.key(speaker).to_string();
                if let Some(zone) = self.zone_id() {
                    self.regroup(|app| app.move_to_zone(&key, &zone));
                }
            }
            Step::LeaveZone(speaker) => {
                let key = self.key(speaker).to_string();
                self.regroup(|app| app.remove_from_zone(&key));
            }
            Step::ZoneVolume(to) => {
                if let Some(zone) = self.zone_id() {
                    self.book.zones.insert(zone.clone(), to);
                    self.act(|app| app.set_zone_volume(&zone, to));
                }
            }
            Step::DeleteZone => {
                if let Some(zone) = self.zone_id() {
                    self.regroup(|app| app.delete_zone(&zone));
                }
            }
            Step::DeviceLevel(output, level, told) => self.turn_device(output, level, told),
            Step::DeviceMute(output, muted) => {
                let id = self.output(output);
                self.audio().mute_output(&id, muted);
                // 0.9.4 notes the level at any change it is told of (`reported`).
                let dev = self.book.devs.get_mut(&id).unwrap();
                if dev.playing.is_some() {
                    dev.kept = Some(dev.level);
                }
                self.act(|app| app.follow_volumes());
            }
            Step::Switch(speaker, on) => {
                let key = self.key(speaker).to_string();
                self.act(|app| app.set_speaker_enabled(&key, on));
            }
            Step::Unplug(output) => self.unplug(output),
            Step::Plug(output, moved) => self.plug(output, moved),
            Step::Default(output) => self.pick_default(output),
            Step::Busy(output, busy) => {
                let id = self.output(output);
                let error = busy.then_some(BackendError::DeviceBusy);
                self.audio().fail_output(&id, error);
                if busy {
                    self.audio().end_renderer(&id);
                    let free = self.console().as_deref() != Some(id.as_str())
                        && self.present.contains(&id)
                        && self.book.devs[&id].playing.is_none();
                    if free && self.aside.coin() {
                        self.audio().hide_output_volume(&id);
                        self.unread.insert(id.clone());
                    }
                    self.busy.insert(id);
                } else {
                    if self.unread.remove(&id) {
                        let level = self.book.devs[&id].level as f32;
                        self.audio().set_output_level(&id, level);
                    }
                    self.busy.remove(&id);
                }
                self.act(|app| app.poll());
            }
            Step::Away(speaker, away) => self.goes_away(speaker, away),
            Step::NetworkPlays(speaker) => self.network_plays(speaker),
            Step::AutoConnect(speaker) => {
                let key = self.key(speaker).to_string();
                self.act(|app| app.set_auto_connect(&key, true));
            }
            Step::SavePreset => self.save_preset(),
            Step::Recall(index) => {
                if let Some(preset) = self.book.presets.get(index).cloned() {
                    let id = preset.id.clone();
                    self.recalled = Some(preset);
                    self.act(|app| Backend::recall_preset(app, &id));
                }
            }
            Step::HoldFades => self.audio().driver().hold_fades(true),
            Step::Wait(span) => self.wait(span),
        }
        // These end with a look of the app's own.
        let moved = self.present.len() != here;
        if matches!(step, Step::Unplug(_) | Step::Plug(..)) && moved
            || matches!(
                step,
                Step::Wait(_)
                    | Step::Busy(..)
                    | Step::Away(..)
                    | Step::Quit { .. }
                    | Step::Kill { .. }
            )
        {
            self.den_row_moved = false;
            for dev in self.book.devs.values_mut() {
                dev.unlooked = None;
            }
        } else if matches!(step, Step::Switch(..)) {
            // Switching a speaker ends by taking the system's reports, levels too.
            for dev in self.book.devs.values_mut() {
                dev.unlooked = None;
            }
        }
    }
}

static WALKS: AtomicU64 = AtomicU64::new(0);

fn walk(seed: u64, steps: &[Step], told: bool) -> Outcome {
    let walk = WALKS.fetch_add(1, Ordering::Relaxed);
    let dir = test_dir(&format!("any-order-{walk}"));
    let mut world = World::new(&mut Random(seed), dir.clone());
    for (at, step) in steps.iter().enumerate() {
        world.at = at + 1;
        world.told = told;
        if world.out.fault.is_none() {
            world.take(*step);
            if told {
                world.tell_state(&format!("{step:?}"));
                world.tell_file();
            }
        }
    }
    let out = std::mem::take(&mut world.out);
    drop(world);
    let _ = std::fs::remove_dir_all(dir);
    out
}

fn outcome(seed: u64, steps: &[Step]) -> Outcome {
    catch_unwind(AssertUnwindSafe(|| walk(seed, steps, false))).unwrap_or_else(|panic| {
        let text = panic.downcast_ref::<String>().cloned();
        let text = text.or_else(|| {
            let text = panic.downcast_ref::<&str>();
            text.map(|text| (*text).to_owned())
        });
        Outcome {
            fault: Some(Fault {
                rule: 'P',
                why: "a panic",
                who: text.unwrap_or_default().chars().take(200).collect(),
                db: 0.0,
                step: steps.len(),
            }),
            ..Outcome::default()
        }
    })
}

fn steps_of(seed: u64) -> Vec<Step> {
    let mut random = Random(seed ^ 0x5DEE_CE66);
    let mut steps: Vec<Step> = (0..STEPS).map(|_| random.step()).collect();
    if random.below(4) == 0 {
        let at = random.index(steps.len() as u64);
        let met = where_the_computer_plays(random.index(3));
        let end = (at + met.len()).min(steps.len());
        steps.splice(at..end, met);
    }
    steps
}

/// A speaker switched on where the computer plays, with a louder level
/// remembered (S524): five independent steps seldom meet by chance.
fn where_the_computer_plays(output: usize) -> Vec<Step> {
    let mut steps: Vec<Step> = (0..=COOKER).map(|on| Step::Switch(on, false)).collect();
    steps.extend([
        Step::Plug(output, false),
        Step::Default(output),
        Step::DeviceLevel(output, 0.2, true),
        Step::Switch(output, true),
        Step::Start,
        Step::Wait(1500),
        Step::DeviceLevel(output, 0.9, true),
        Step::Wait(1500),
        Step::Stop,
        Step::Switch(output, false),
        Step::Wait(7000),
        Step::Start,
        Step::Wait(1500),
        Step::Switch(output, true),
    ]);
    steps
}

/// The fewest steps that still give the same fault.
fn shrunk(seed: u64, mut steps: Vec<Step>, fault: &Fault) -> (Vec<Step>, Fault) {
    let mut last = fault.clone();
    steps.truncate(fault.step.max(1));
    for size in [16, 8, 4, 2, 1, 1] {
        let mut at = 0;
        while at < steps.len() {
            let end = (at + size).min(steps.len());
            let mut fewer = steps.clone();
            fewer.drain(at..end);
            let found = outcome(seed, &fewer).fault;
            if let Some(found) =
                found.filter(|found| found.rule == fault.rule && found.why == fault.why)
            {
                steps = fewer;
                last = found;
            } else {
                at += size;
            }
        }
    }
    (steps, last)
}

fn asked(name: &str, or: u64) -> u64 {
    let asked = std::env::var(name).ok();
    asked.and_then(|text| text.parse().ok()).unwrap_or(or)
}

// covers: S70, S71, S472, S521, S522, S524, S525
#[test]
fn in_any_order_no_speaker_plays_louder_than_the_user_set_it_nor_than_0_9_4_did() {
    let from = asked("AUDIOSYNC_ORDERS_FROM", 0);
    let count = asked("AUDIOSYNC_ORDERS", 200);
    let list = std::env::var("AUDIOSYNC_SEEDS").unwrap_or_default();
    let mut seeds: Vec<u64> = list.split(' ').flat_map(str::parse::<u64>).collect();
    if seeds.is_empty() {
        seeds.extend(from..from + count);
    }
    let next = AtomicUsize::new(0);
    let found: Mutex<Vec<(u64, Fault)>> = Mutex::default();
    let named: Mutex<BTreeMap<&str, (u64, u64)>> = Mutex::default();
    let checks: Mutex<BTreeMap<char, u64>> = Mutex::default();
    let looked: Mutex<Duration> = Mutex::default();
    let met: Mutex<BTreeMap<&str, (u64, u64)>> = Mutex::default();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let Some(&seed) = seeds.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        return;
                    };
                    let out = outcome(seed, &steps_of(seed));
                    for (name, times) in out.named {
                        let mut named = named.lock().unwrap();
                        let entry = named.entry(name).or_default();
                        *entry = (entry.0 + 1, entry.1 + times);
                    }
                    {
                        let mut looked = looked.lock().unwrap();
                        *looked = out.looked.max(*looked);
                    }
                    for (what, times) in out.met {
                        let mut met = met.lock().unwrap();
                        let entry = met.entry(what).or_default();
                        *entry = (entry.0 + 1, entry.1 + times);
                    }
                    for (rule, times) in out.checks {
                        *checks.lock().unwrap().entry(rule).or_default() += times;
                    }
                    if let Some(fault) = out.fault {
                        found.lock().unwrap().push((seed, fault));
                    }
                }
            });
        }
    });
    let linux = seeds.iter().filter(|seed| Random(**seed).coin()).count();
    let count = seeds.len();
    println!(
        "ORDERS {count} from {}, {linux} of them on Linux, the others on Windows",
        seeds[0]
    );
    let looked = looked.into_inner().unwrap();
    println!("CHECKS back on a speaker during a late read, at most {looked:?}");
    for (rule, times) in checks.into_inner().unwrap() {
        println!("CHECKS {rule} {times}");
    }
    for (what, (orders, times)) in met.into_inner().unwrap() {
        println!("MET {orders} orders, {times} times: {what}");
    }
    for (name, (orders, times)) in named.into_inner().unwrap() {
        println!("NAMED {orders} orders, {times} times: {name}");
    }
    let mut causes: BTreeMap<(char, &str), Vec<(u64, Fault)>> = BTreeMap::new();
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(seed, _)| *seed);
    for (seed, fault) in found {
        let cause = causes.entry((fault.rule, fault.why)).or_default();
        cause.push((seed, fault));
    }
    for ((rule, why), orders) in &causes {
        println!("RED {rule} {} orders: {why}", orders.len());
        let seeds: Vec<u64> = orders.iter().map(|(seed, _)| *seed).collect();
        println!("  seeds {seeds:?}");
        let mut shortest: Vec<_> = orders
            .iter()
            .take(12)
            .map(|(seed, fault)| (*seed, shrunk(*seed, steps_of(*seed), fault)))
            .collect();
        shortest.sort_by_key(|(_, (steps, _))| steps.len());
        for (seed, (steps, fault)) in &shortest {
            println!(
                "  seed {seed}, step {}, {}, {:+.1} dB: {steps:?}",
                fault.step, fault.who, fault.db
            );
        }
        for (seed, (steps, _)) in &shortest {
            println!("  TRACE of seed {seed}");
            let _ = catch_unwind(|| walk(*seed, steps, true));
        }
    }
    assert!(causes.is_empty(), "{} kinds of red orders", causes.len());
}

/// The found level of before a kill goes back only over the copy's own.
// covers: S472, S524
#[test]
fn a_volume_set_after_a_kill_outlasts_the_one_from_before_it() {
    let mut red = Vec::new();
    for output in [0, 1] {
        let killed = [
            Step::DeviceLevel(output, 0.9, true),
            Step::Switch(output, true),
            Step::Wait(1500),
            Step::DeviceLevel(output, 0.5, true),
        ];
        let turned = Step::DeviceLevel(output, 0.2, true);
        let ends = [Step::Wait(1500), Step::Stop, Step::Wait(7000)];
        let on = Step::Switch(output, true);
        let scenes = [
            (
                "read while it plays",
                vec![Step::Kill { held: true }, turned, on, Step::ReadFile],
            ),
            (
                "read before it plays",
                vec![
                    Step::Kill { held: true },
                    turned,
                    Step::ReadFile,
                    on,
                    Step::Start,
                ],
            ),
            (
                "read, then turned",
                vec![
                    Step::Kill { held: true },
                    Step::ReadFile,
                    turned,
                    on,
                    Step::Start,
                ],
            ),
            (
                "unplugged at the launch",
                vec![
                    Step::Unplug(output),
                    Step::Kill { held: false },
                    Step::Plug(output, false),
                    turned,
                    on,
                    Step::Start,
                ],
            ),
        ];
        for (scene, middle) in scenes {
            for seed in 0..4 {
                let steps = [&killed[..], &middle, &ends].concat();
                let out = outcome(seed, &steps);
                let older = out.named.contains_key(OLDER);
                println!("SCENE output {output}, seed {seed}, {scene}: as 0.9.4 {older}");
                if let Some(fault) = out.fault {
                    println!("RED SCENE output {output}, seed {seed}, {scene}: {fault:?}");
                    red.push(scene);
                }
            }
        }
    }
    assert!(red.is_empty(), "{red:?}");
}

/// A speaker's louder remembered level goes on only once the computer's own
/// sound has left that output.
// covers: S524
#[test]
fn a_speaker_switched_on_where_the_computer_plays_never_lifts_it() {
    let steps = [
        Step::Switch(0, false),
        Step::DeviceLevel(0, 0.2, true),
        Step::Switch(0, true),
        Step::Wait(1500),
        Step::DeviceLevel(0, 0.9, true),
        Step::Wait(1500),
        Step::Switch(0, false),
        Step::Wait(7000),
        Step::Stop,
        Step::Wait(7000),
        Step::Start,
        Step::Wait(1500),
        Step::Switch(0, true),
        Step::Wait(7000),
    ];
    for seed in 0..4 {
        let out = outcome(seed, &steps);
        println!("SCENE lift, seed {seed}: {:?} {:?}", out.fault, out.named);
        assert_eq!(out.fault, None);
    }
}

/// The user picks the output that plays as the default in a session, `span` ms
/// before a stop: its level at the stop and one look later. With `fade` its
/// stream takes time to fade out, as a real one does.
fn stop_on_the_picked_default(linux: bool, set: [f64; 2], span: u64, fade: bool) -> [f64; 2] {
    let [found, heard] = set;
    let dir = test_dir(&format!("any-order-stop-{linux}-{found}-{span}-{fade}"));
    let seed = (0..).find(|seed| Random(*seed).coin() == linux);
    let mut world = World::new(&mut Random(seed.unwrap()), dir.clone());
    for speaker in 0..=COOKER {
        world.take(Step::Switch(speaker, false));
    }
    world.take(Step::Default(0));
    world.take(Step::DeviceLevel(0, found, true));
    world.take(Step::Switch(0, true));
    world.take(Step::Start);
    world.take(Step::Wait(1500));
    world.take(Step::DeviceLevel(0, heard, true));
    world.take(Step::Wait(1500));
    world.take(Step::Default(0));
    world.take(Step::Wait(span));
    assert!(near(world.book.devs[SPEAKERS].level, heard, 1e-3));
    if fade {
        world.take(Step::HoldFades);
    }
    world.take(Step::Stop);
    let stopped = world.book.devs[SPEAKERS].level;
    world.take(Step::Wait(POLL));
    let looked = world.book.devs[SPEAKERS].level;
    world.take(Step::Wait(7000));
    assert_eq!(world.book.devs[SPEAKERS].level, looked, "it stays there");
    drop(world);
    let _ = std::fs::remove_dir_all(dir);
    [stopped, looked]
}

/// A stop puts the found level back within one look; until then the output
/// keeps the one heard in the session, louder or quieter.
// covers: S472
#[test]
fn a_stop_keeps_the_heard_level_of_a_picked_default_for_one_look_at_most() {
    for linux in [false, true] {
        for [found, heard] in [[0.2, 0.9], [0.9, 0.2]] {
            for (span, fade) in [(500, false), (500, true), (3500, false), (3500, true)] {
                let [stopped, looked] =
                    stop_on_the_picked_default(linux, [found, heard], span, fade);
                println!(
                    "SCENE stop, Linux {linux}, found {found}, heard {heard}, picked {span} ms \
                     before, fades {fade}: {stopped} at the stop, {looked} one look later"
                );
                assert!(near(looked, found, 1e-3), "put back at the next look");
                let kept = near(stopped, heard, 1e-3);
                assert!(kept || near(stopped, found, 1e-3), "nothing in between");
                assert!(kept || !fade, "a fade is heard out at the level it had");
            }
        }
    }
}

/// Whether the window that shows this state takes the volume keys (S429).
fn takes_keys(world: &World) -> bool {
    let state = world.app.as_ref().unwrap().snapshot();
    state.running && !state.no_speaker_on && !state.computer_plays
}

/// One volume key at `at` ms from the click that switches the first speaker
/// on, `None` for none: what it moved, the computer's level, Master and the
/// speaker's gain at the end, and the computer's level after a stop.
fn key_around_the_switch(local: bool, key: Option<(i64, bool)>) -> (&'static str, [f64; 4]) {
    let dir =
        test_dir(&format!("any-order-key-{local}-{key:?}").replace(['(', ')', ',', ' '], "-"));
    // The first draw says whether it is Linux.
    let seed = (0..).find(|seed| !Random(*seed).coin());
    let mut world = World::new(&mut Random(seed.unwrap()), dir.clone());
    for speaker in 0..=COOKER {
        world.take(Step::Switch(speaker, false));
    }
    world.take(Step::Default(0));
    world.take(Step::DeviceLevel(0, 0.3, true));
    world.take(Step::Row(DEN, 50.0));
    world.take(Step::Row(1, 50.0));
    world.take(Step::Master(60.0));
    assert!(!world.linux);
    world.take(Step::Start);
    world.take(Step::Wait(1500));
    assert_eq!(world.console().as_deref(), Some(SPEAKERS));
    assert!(!takes_keys(&world), "the computer plays by itself");
    let mut moved = "nothing";
    let mut press = |world: &mut World, up: bool| {
        if takes_keys(world) {
            let master = world.book.master;
            world.take(Step::Master(if up { master + 3.0 } else { master - 3.0 }));
            moved = "Master";
        } else {
            let level = world.book.devs[SPEAKERS].level;
            let level = if up { level + 0.02 } else { level - 0.02 };
            world.take(Step::DeviceLevel(3, level, true));
            moved = "the computer";
        }
    };
    let hold = |world: &mut World, ms: i64| {
        let ms = u64::try_from(ms).unwrap();
        world.audio().hold_ui_loop(Duration::from_millis(ms));
    };
    if let Some((at, up)) = key.filter(|(at, _)| *at < 0) {
        press(&mut world, up);
        hold(&mut world, -at);
    }
    world.take(Step::Switch(if local { 1 } else { DEN }, true));
    assert_eq!(world.console().as_deref(), Some(CABLE), "at the click");
    assert!(takes_keys(&world), "the default and the keys in one call");
    if let Some((at, up)) = key.filter(|(at, _)| *at >= 0) {
        hold(&mut world, at);
        press(&mut world, up);
    }
    world.take(Step::NetworkPlays(DEN));
    world.take(Step::Wait(2500));
    let level = world.book.devs[SPEAKERS].level;
    let gain = if local {
        f64::from(world.audio().playing_params(HEADSET).unwrap().gain)
    } else {
        sent_gain(world.den_sent.unwrap()) * world.den_master
    };
    let master = world.book.master;
    world.take(Step::Stop);
    world.take(Step::Wait(7000));
    let stopped = world.book.devs[SPEAKERS].level;
    assert_eq!(world.out.fault, None);
    let _ = std::fs::remove_dir_all(dir);
    (moved, [level, master, gain, stopped])
}

/// A volume key does one thing: the computer's before the first speaker is
/// switched on, Master's from then on.
// covers: S429, S522
#[test]
fn a_volume_key_as_the_first_speaker_is_switched_on_moves_the_computer_or_master() {
    for local in [false, true] {
        let (_, none) = key_around_the_switch(local, None);
        for at in [-100, -20, 0, 20, 100, 500] {
            for up in [false, true] {
                let (moved, ends) = key_around_the_switch(local, Some((at, up)));
                println!(
                    "SCENE key, local {local}, {at} ms, up {up}: moved {moved}, level, Master, \
                     gain, after a stop {ends:?}, without it {none:?}"
                );
                let [level, master, gain, stopped] = ends;
                assert_eq!(moved == "Master", at >= 0);
                assert_eq!(near(level, none[0], 1e-6), at >= 0);
                assert_eq!(near(master, none[1], 1e-6), at < 0);
                assert!(level <= none[0] + 0.02 + 1e-6 && stopped <= none[3] + 0.02 + 1e-6);
                assert!(gain <= none[2] * gain_for_position(63.0) / gain_for_position(60.0) + 1e-6);
            }
        }
    }
}
