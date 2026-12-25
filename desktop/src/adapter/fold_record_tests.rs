//! A fold kept whole or not at all (S545), through the adapter and the real
//! settings file: AudioSync is killed, the power goes, an old volume comes back.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use audiosync_core::policy::system_volume::position_db;

use super::*;
use crate::audio::controller::Driver;
use crate::audio::mock::{MockBackend, VolumeWrite};
use crate::settings::{SavedPresetMember, SavedSpeaker};

const SPEAKERS: &str = "speakers";
const HEADPHONES: &str = "headphones";
const OUTPUTS: [&str; 2] = [SPEAKERS, HEADPHONES];
const PLAYER_PID: u32 = 2000;

/// Between two polls.
const TICK: Duration = Duration::from_millis(100);

/// Past the 5 s a lower volume may take to show.
const SETTLED: Duration = Duration::from_millis(6500);

/// What rounding the volume and the row down may take off, in dB.
const ROUNDED_DB: f64 = 1.6;

const SLACK_DB: f64 = 0.01;

/// When the volume AudioSync writes shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    AtOnce,
    After(Duration),
    Never,
}

/// The computer and the user's settings before the update.
#[derive(Clone, Copy, Debug)]
struct Case {
    untagged: bool,
    shows: Shows,
    /// Percent.
    volumes: [f64; 2],
    master: f64,
    rows: [f64; 2],
}

impl Case {
    fn heard_before(&self) -> [f64; 2] {
        [0, 1].map(|index| {
            position_db(self.volumes[index])
                + position_db(self.rows[index])
                + position_db(self.master)
        })
    }

    fn settings(&self) -> Settings {
        let speaker = |index: usize| SavedSpeaker {
            enabled: true,
            volume: self.rows[index],
            ..SavedSpeaker::default()
        };
        let member = |index: usize| SavedPresetMember {
            key: key(OUTPUTS[index]),
            volume: Some(self.rows[index]),
        };
        Settings {
            master_volume: self.master,
            system_master: None,
            outputs: [0, 1]
                .map(|index| (OUTPUTS[index].to_owned(), speaker(index)))
                .into(),
            speaker_presets: vec![settings::SavedPreset {
                id: "preset:1".to_owned(),
                name: "Evening".to_owned(),
                members: vec![member(0), member(1)],
                master_volume: Some(self.master),
                ..settings::SavedPreset::default()
            }],
            ..Settings::default()
        }
    }
}

fn key(output: &str) -> String {
    format!("lc:{output}")
}

/// A computer between two launches.
#[derive(Clone)]
struct Pc {
    file: PathBuf,
    untagged: bool,
    boot: u64,
    levels: [f32; 2],
    muted: bool,
    default: Option<&'static str>,
    /// The speakers are plugged in.
    plugged: bool,
}

impl Pc {
    fn new(name: &str, case: &Case) -> Pc {
        let file = crate::debug_log::test_dir(name).join(settings::FILE_NAME);
        let saved = SettingsFile::at(file.clone()).save(&case.settings());
        saved.expect("the settings from before the update are saved");
        Pc {
            file,
            untagged: case.untagged,
            boot: 1,
            levels: case.volumes.map(|volume| (volume / 100.0) as f32),
            muted: false,
            default: Some(SPEAKERS),
            plugged: true,
        }
    }

    fn launch(&self) -> AudioAdapter<MockBackend> {
        let mut audio = MockBackend::empty();
        if self.plugged {
            audio.connect_output(SPEAKERS, "Speakers");
        }
        audio.connect_output(HEADPHONES, "Headphones");
        audio.add_app(PLAYER_PID, "player.exe");
        audio.read_decibels(self.untagged);
        audio.set_boot(self.boot);
        if let Some(default) = self.default {
            audio.set_default_output(default);
        }
        for (output, level) in OUTPUTS.iter().zip(self.levels) {
            audio.set_output_level(output, level);
        }
        audio.mute_output(SPEAKERS, self.muted);
        let saver = settings::fold_saver(Some(self.file.clone()));
        audio.set_fold_saver(saver);
        let file = SettingsFile::at(self.file.clone());
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file)
    }

    fn records(&self) -> usize {
        let file = std::fs::read(&self.file).expect("the settings file reads");
        let file: serde_json::Value = serde_json::from_slice(&file).expect("it is JSON");
        let records = file.get("master_folds").and_then(|folds| folds.as_object());
        records.map_or(0, serde_json::Map::len)
    }
}

type Adapter = AudioAdapter<MockBackend>;

fn plays(adapter: &mut Adapter, on: bool) {
    for output in OUTPUTS {
        adapter.set_speaker_enabled(&key(output), on);
    }
    adapter.poll();
}

fn levels(adapter: &mut Adapter) -> [f32; 2] {
    let driver = adapter.audio.driver_mut();
    OUTPUTS.map(|output| driver.endpoint_volume(output).expect("it reads").level)
}

/// How loud each speaker plays, with the computer's volume, in dB.
fn heard(adapter: &mut Adapter) -> [f64; 2] {
    OUTPUTS.map(|output| {
        let Some(params) = adapter.audio.playing_params(output) else {
            return f64::NEG_INFINITY;
        };
        let driver = adapter.audio.driver_mut();
        let volume = driver.endpoint_volume(output).expect("it reads");
        if volume.muted {
            return f64::NEG_INFINITY;
        }
        position_db(f64::from(volume.level) * 100.0) + 20.0 * f64::from(params.gain).log10()
    })
}

/// One tick, in which the volumes written long enough ago show.
fn ticks(adapter: &mut Adapter, shows: Shows) {
    adapter.audio.hold_ui_loop(TICK);
    if let Shows::After(time) = shows {
        while adapter
            .audio
            .oldest_late_write()
            .is_some_and(|age| age >= time)
        {
            adapter.audio.apply_late_write();
            adapter.audio.follow_volumes();
        }
    }
    adapter.poll();
}

/// A speaker that plays louder than `had`, if any.
fn louder(adapter: &mut Adapter, had: [f64; 2]) -> Option<String> {
    let now = heard(adapter);
    let index = (0..2).find(|&index| now[index] > had[index] + SLACK_DB)?;
    let (now, had) = (now[index], had[index]);
    Some(format!("{} at {now:.2} dB, not {had:.2}", OUTPUTS[index]))
}

/// What a kill leaves at some moment of a session.
#[derive(Clone)]
struct Left {
    when: String,
    file: Vec<u8>,
    levels: [f32; 2],
    default: Option<&'static str>,
}

/// What the user does while the fold is on its way.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Meanwhile {
    Nothing,
    /// The other output becomes the default after 0.2 s.
    PicksAnother,
}

/// The first start after the update. Gives what a kill leaves before and after
/// each write and at each tick, and checks that nothing plays louder.
fn first_start(pc: &Pc, case: &Case, meanwhile: Meanwhile) -> (Vec<Left>, Adapter) {
    let before = case.heard_before();
    let before = before.map(|heard| if pc.muted { f64::NEG_INFINITY } else { heard });
    let mut adapter = pc.launch();
    let at_writes = Arc::new(Mutex::new(Vec::new()));
    let (writes, file) = (at_writes.clone(), pc.file.clone());
    adapter.audio.look_at_volume_writes(move |_| {
        let file = std::fs::read(&file).expect("the settings file reads");
        writes.lock().unwrap().push(file);
    });
    match case.shows {
        Shows::AtOnce => {}
        Shows::After(_) => adapter.audio.delay_volume_writes(),
        Shows::Never => adapter.audio.ignore_volume_writes(true),
    }
    let mut left: Vec<Left> = Vec::new();
    let mut default = pc.default;
    let mut at = levels(&mut adapter);
    let mut time = Duration::ZERO;
    while time < SETTLED {
        if time == TICK {
            plays(&mut adapter, true);
        } else {
            ticks(&mut adapter, case.shows);
        }
        if time == TICK * 3 && meanwhile == Meanwhile::PicksAnother {
            default = Some(HEADPHONES);
            adapter.audio.set_default_output(HEADPHONES);
            adapter.poll();
        }
        let now = levels(&mut adapter);
        for file in at_writes.lock().unwrap().drain(..) {
            for (when, levels) in [("before a write", at), ("after a write", now)] {
                left.push(Left {
                    when: format!("{when} at {time:?}"),
                    file: file.clone(),
                    levels,
                    default,
                });
            }
        }
        let file = std::fs::read(&pc.file).expect("the settings file reads");
        if left
            .last()
            .is_none_or(|last| last.file != file || last.levels != now)
        {
            left.push(Left {
                when: format!("at {time:?}"),
                file,
                levels: now,
                default,
            });
        }
        if time > Duration::ZERO {
            let louder = louder(&mut adapter, before);
            assert_eq!(louder, None, "{case:?}, {meanwhile:?}, at {time:?}");
        }
        at = now;
        time += TICK;
    }
    (left, adapter)
}

/// A start on what a kill or a power cut left, up to the level that stands. It
/// plays nothing louder than `before`, and folds nothing once more.
fn starts_as_loud(pc: &Pc, shows: Shows, before: [f64; 2], case: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut adapter = pc.launch();
    let boot = adapter.audio.boot();
    let case = format!("{case}, boot {boot:?}");
    if shows == Shows::Never {
        adapter.audio.ignore_volume_writes(true);
    }
    plays(&mut adapter, true);
    let mut time = Duration::ZERO;
    while time < SETTLED && wrong.is_empty() {
        if let Some(louder) = louder(&mut adapter, before) {
            wrong.push(format!("{case}: {louder} after {time:?}"));
        }
        ticks(&mut adapter, shows);
        time += TICK;
    }
    // A fold not kept yet waits until its output is the default one again.
    let waits = |output| pc.default == Some(HEADPHONES) && output == SPEAKERS;
    let mut quieter = |adapter: &mut Adapter, when: &str| {
        for ((now, before), output) in heard(adapter).into_iter().zip(before).zip(OUTPUTS) {
            if now < before - ROUNDED_DB && !waits(output) {
                wrong.push(format!(
                    "{case}: {output} at {now:.2} dB {when}, under {before:.2}"
                ));
            }
        }
    };
    quieter(&mut adapter, "in the end");
    adapter
        .recall_preset("preset:1")
        .expect("the preset exists");
    ticks(&mut adapter, shows);
    quieter(&mut adapter, "from a preset");
    if let Some(louder) = louder(&mut adapter, before) {
        wrong.push(format!("{case}: {louder} from a preset"));
    }
    wrong
}

const SHOWS: [Shows; 4] = [
    Shows::AtOnce,
    Shows::After(Duration::from_millis(300)),
    Shows::After(Duration::from_secs(3)),
    Shows::Never,
];

/// The cases of S545's table that write a volume, with the other output's.
fn cases() -> impl Iterator<Item = Case> {
    let of = |(volume, master, row): (f64, f64, f64)| {
        [true, false].into_iter().flat_map(move |untagged| {
            SHOWS.map(|shows| Case {
                untagged,
                shows,
                volumes: [volume, 100.0],
                master,
                rows: [row, 40.0],
            })
        })
    };
    [
        (50.0, 70.0, 100.0),
        (50.0, 70.0, 25.0),
        (100.0, 5.0, 100.0),
        (100.0, 100.0, 25.0),
        (50.0, 0.0, 25.0),
    ]
    .into_iter()
    .flat_map(of)
}

fn fails(wrong: &[String]) {
    let first: Vec<_> = wrong.iter().take(12).collect();
    assert!(wrong.is_empty(), "{} wrong: {first:#?}", wrong.len());
}

/// Every start from what `left` holds: with the volumes the kill left, and
/// after a restart that kept them, brought the ones from before back, or some
/// from before those.
fn next_starts(pc: &Pc, case: &Case, left: &[Left]) -> Vec<String> {
    let mut wrong = Vec::new();
    let found = case.volumes.map(|volume| (volume / 100.0) as f32);
    let older = found.map(|level| (level + 0.2).min(1.0));
    for moment in left {
        let starts = [
            ("the volumes as left", moment.levels, 1),
            ("a restart that kept them", moment.levels, 2),
            ("the old volumes back", found, 2),
            ("still older volumes back", older, 2),
        ];
        for (way, levels, boot) in starts {
            // Nothing was written yet, so nobody but the user moved it there.
            if way == "still older volumes back" && !moment.when.contains("a write") {
                continue;
            }
            std::fs::write(&pc.file, &moment.file).expect("the file is put back");
            let next = Pc {
                levels,
                boot,
                default: moment.default,
                ..pc.clone()
            };
            let name = format!("{case:?}, killed {}, {way}", moment.when);
            let shows = match case.shows {
                Shows::Never => Shows::Never,
                _ => Shows::AtOnce,
            };
            wrong.extend(starts_as_loud(&next, shows, case.heard_before(), &name));
        }
    }
    wrong
}

// covers: S502, S516, S545
#[test]
fn a_kill_at_each_save_and_write_leaves_no_speaker_louder_and_no_fold_twice() {
    let mut wrong = Vec::new();
    for case in cases() {
        let pc = Pc::new("fold-record-kill", &case);
        let (left, adapter) = first_start(&pc, &case, Meanwhile::Nothing);
        drop(adapter);
        wrong.extend(next_starts(&pc, &case, &left));
    }
    fails(&wrong);
}

// covers: S502, S506, S545
#[test]
fn a_default_output_left_before_its_fold_shows_is_no_louder_after_a_kill() {
    let mut wrong = Vec::new();
    for case in cases().filter(|case| case.master > 0.0) {
        let pc = Pc::new("fold-record-left", &case);
        let (left, adapter) = first_start(&pc, &case, Meanwhile::PicksAnother);
        drop(adapter);
        wrong.extend(next_starts(&pc, &case, &left));
    }
    fails(&wrong);
}

// covers: S506, S545
#[test]
fn a_volume_lost_days_after_the_fold_leaves_every_speaker_as_the_user_last_had_it() {
    let mut wrong = Vec::new();
    for untagged in [true, false] {
        for (moved, again) in [(0.1, 0.2), (0.6, 0.3), (0.2, 0.0)] {
            let case = Case {
                untagged,
                shows: Shows::AtOnce,
                volumes: [50.0, 100.0],
                master: 70.0,
                rows: [100.0, 40.0],
            };
            let mut pc = Pc::new("fold-record-days", &case);
            let (_, mut adapter) = first_start(&pc, &case, Meanwhile::Nothing);
            pc.levels = levels(&mut adapter);
            // Relaunched in the same boot, he moves the volume.
            let mut had = [0.0; 2];
            for (days, to) in [moved, again].into_iter().enumerate() {
                drop(adapter);
                adapter = pc.launch();
                plays(&mut adapter, true);
                for _ in 0..10 {
                    ticks(&mut adapter, Shows::AtOnce);
                }
                let name = format!("untagged {untagged}, {moved} then {again}, restart {days}");
                if days > 0 {
                    wrong.extend(
                        louder(&mut adapter, had)
                            .map(|louder| format!("{name}: {louder}, once the level stood")),
                    );
                }
                adapter.audio.set_output_level(SPEAKERS, to);
                adapter.audio.follow_volumes();
                for _ in 0..10 {
                    ticks(&mut adapter, Shows::AtOnce);
                }
                had = heard(&mut adapter);
                // The computer lost each of its volumes since.
                pc.boot += 1;
                pc.levels = case.volumes.map(|volume| (volume / 100.0) as f32);
                // Back below the last level, the computer itself is quieter.
                let below = position_db(case.volumes[0]) - position_db(f64::from(to) * 100.0);
                let least = [had[0] + below.min(0.0), had[1]];
                wrong.extend(lost_days_later(&pc, had, least, &name));
            }
        }
    }
    fails(&wrong);
}

/// A start with the volume from before the fold back.
fn lost_days_later(pc: &Pc, had: [f64; 2], least: [f64; 2], name: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    let file = std::fs::read(&pc.file).expect("the settings file reads");
    let mut adapter = pc.launch();
    plays(&mut adapter, true);
    for tick in 0..20 {
        if let Some(louder) = louder(&mut adapter, had) {
            wrong.push(format!("{name}: {louder} at tick {tick}"));
            break;
        }
        ticks(&mut adapter, Shows::AtOnce);
    }
    let now = heard(&mut adapter);
    if (0..2).any(|index| now[index] < least[index] - ROUNDED_DB) {
        wrong.push(format!("{name}: {now:.2?} dB, under {least:.2?}"));
    }
    drop(adapter);
    std::fs::write(&pc.file, file).expect("the file is put back");
    wrong
}

/// The speakers' fold is kept and the user picks the other output. Then the
/// power goes, and the speakers' old volume comes back. Gives how loud each
/// speaker was, and the speakers with the default output's own gain.
fn left_and_lost(name: &str, untagged: bool) -> (Pc, [f64; 2], f64) {
    let case = Case {
        untagged,
        shows: Shows::AtOnce,
        volumes: [50.0, 100.0],
        master: 70.0,
        rows: [100.0, 40.0],
    };
    let mut pc = Pc::new(name, &case);
    let (_, mut adapter) = first_start(&pc, &case, Meanwhile::Nothing);
    adapter.audio.set_default_output(HEADPHONES);
    for _ in 0..10 {
        ticks(&mut adapter, Shows::AtOnce);
    }
    let had = heard(&mut adapter);
    pc.default = Some(HEADPHONES);
    pc.boot = 2;
    let [speakers, headphones] = levels(&mut adapter);
    pc.levels = [0.5, headphones];
    (pc, had, position_db(f64::from(speakers) * 100.0))
}

// covers: S545
#[test]
fn a_volume_lost_on_another_output_than_the_default_is_seen_at_the_next_launch() {
    let mut wrong = Vec::new();
    for untagged in [true, false] {
        let (pc, had, _) = left_and_lost("fold-record-other", untagged);
        wrong.extend(lost_days_later(
            &pc,
            had,
            had,
            &format!("untagged {untagged}"),
        ));
    }
    fails(&wrong);
}

// covers: S545
#[test]
fn a_volume_lost_on_an_output_not_there_at_the_launch_is_seen_as_it_comes_back() {
    for untagged in [true, false] {
        for picked in [false, true] {
            let (mut pc, mut had, as_default) = left_and_lost("fold-record-back", untagged);
            if picked {
                had[0] = as_default;
            }
            pc.plugged = false;
            let mut adapter = pc.launch();
            plays(&mut adapter, true);
            for _ in 0..10 {
                ticks(&mut adapter, Shows::AtOnce);
            }
            adapter.audio.connect_output(SPEAKERS, "Speakers");
            adapter.audio.set_output_level(SPEAKERS, pc.levels[0]);
            if picked {
                adapter.audio.set_default_output(SPEAKERS);
            }
            adapter.poll();
            let case = format!("untagged {untagged}, picked {picked}");
            for tick in 0..30 {
                let louder = louder(&mut adapter, had);
                assert_eq!(louder, None, "{case}, at tick {tick}");
                ticks(&mut adapter, Shows::AtOnce);
            }
            let now = heard(&mut adapter)[0];
            assert!(now >= had[0] - ROUNDED_DB, "{case}: {now:.2} dB, {had:.2?}");
        }
    }
}

// covers: S545
#[test]
fn a_record_goes_once_a_restart_kept_the_volume_and_stays_while_no_output_is_the_default() {
    for untagged in [true, false] {
        let case = Case {
            untagged,
            shows: Shows::AtOnce,
            volumes: [50.0, 100.0],
            master: 70.0,
            rows: [100.0, 40.0],
        };
        let mut pc = Pc::new("fold-record-goes", &case);
        let (left, mut adapter) = first_start(&pc, &case, Meanwhile::Nothing);
        pc.levels = levels(&mut adapter);
        drop(adapter);
        assert_eq!(
            pc.records(),
            1,
            "untagged {untagged}: once the fold is kept"
        );
        let seconds = |pc: &Pc| {
            let mut adapter = pc.launch();
            for _ in 0..20 {
                ticks(&mut adapter, Shows::AtOnce);
            }
            adapter
        };
        seconds(&pc);
        assert_eq!(pc.records(), 1, "untagged {untagged}: in the same boot");
        pc.boot = 2;
        seconds(&pc);
        assert_eq!(pc.records(), 0, "untagged {untagged}: after a restart");

        // Killed as the volume was written, and then no output is the default.
        let written = left.iter().find(|left| left.when.contains("after a write"));
        let written = written.expect("a volume was written");
        std::fs::write(&pc.file, &written.file).expect("the file is put back");
        let away = Pc {
            default: None,
            ..pc.clone()
        };
        let mut adapter = seconds(&away);
        adapter.set_speaker_enabled(&key(HEADPHONES), true);
        for _ in 0..20 {
            ticks(&mut adapter, Shows::AtOnce);
        }
        let louder = louder(&mut adapter, case.heard_before());
        assert_eq!(
            louder, None,
            "untagged {untagged}: without a default output"
        );
        drop(adapter);
        assert_eq!(pc.records(), 1, "untagged {untagged}: it waits");
        let wrong = starts_as_loud(&pc, Shows::AtOnce, case.heard_before(), "back again");
        fails(&wrong);
    }
}

// covers: S502, S507, S545
#[test]
fn a_fold_of_a_muted_computer_is_no_louder_after_a_kill_and_the_unmute() {
    let mut wrong = Vec::new();
    for untagged in [true, false] {
        let case = Case {
            untagged,
            shows: Shows::AtOnce,
            volumes: [50.0, 100.0],
            master: 70.0,
            rows: [100.0, 40.0],
        };
        let pc = Pc {
            muted: true,
            ..Pc::new("fold-record-muted", &case)
        };
        let (left, adapter) = first_start(&pc, &case, Meanwhile::Nothing);
        drop(adapter);
        for moment in &left {
            for levels in [moment.levels, [0.5, 1.0]] {
                std::fs::write(&pc.file, &moment.file).expect("the file is put back");
                let next = Pc {
                    levels,
                    boot: 2,
                    ..pc.clone()
                };
                let mut adapter = next.launch();
                plays(&mut adapter, true);
                for tick in 0..40 {
                    if tick == 20 {
                        adapter.audio.mute_output(SPEAKERS, false);
                        adapter.audio.follow_volumes();
                    }
                    ticks(&mut adapter, Shows::AtOnce);
                    if let Some(louder) = louder(&mut adapter, case.heard_before()) {
                        let when = &moment.when;
                        wrong.push(format!("killed {when}, at {levels:?}: {louder}, {tick}"));
                        break;
                    }
                }
            }
        }
    }
    fails(&wrong);
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % end as u64) as usize
    }

    fn coin(&mut self) -> bool {
        self.below(2) == 0
    }

    fn one_of<T: Copy>(&mut self, choices: &[T]) -> T {
        choices[self.below(choices.len())]
    }
}

/// Kills, power cuts, moves and other default outputs in random order, with an
/// account of how loud the user last had each output.
struct Order {
    pc: Pc,
    adapter: Adapter,
    shows: Shows,
    random: Random,
    plays: bool,
    /// How loud he last had each output, as the default one and as another.
    as_default: [f64; 2],
    as_other: [f64; 2],
    /// From an old master of 0, after which another default output still brings
    /// its own sound.
    from_zero: bool,
    /// Its system volume took its row once, or was asked to: from then on it
    /// counts by itself, whatever gain he gives the others.
    folded: [bool; 2],
    /// A fold wrote its volume, and a restart has kept that since.
    wrote: [bool; 2],
    kept: [bool; 2],
    /// The volume writes of this launch looked at so far.
    looked: usize,
    /// The levels a power cut may bring back.
    had: [Vec<f32>; 2],
    /// Nothing made a speaker quieter that the user didn't.
    exact: bool,
    steps: Vec<String>,
}

impl Order {
    fn new(seed: u64, untagged: bool) -> Order {
        let mut random = Random(seed);
        let case = Case {
            untagged,
            shows: Shows::AtOnce,
            volumes: [0, 1].map(|_| random.one_of(&[20.0, 50.0, 80.0, 100.0])),
            master: random.one_of(&[0.0, 5.0, 40.0, 70.0, 100.0]),
            rows: [0, 1].map(|_| random.one_of(&[25.0, 60.0, 100.0])),
        };
        let pc = Pc::new("fold-record-orders", &case);
        let mut order = Order {
            adapter: pc.launch(),
            shows: Shows::AtOnce,
            random,
            plays: false,
            as_default: case.heard_before(),
            as_other: case.heard_before(),
            from_zero: case.master == 0.0,
            folded: [false; 2],
            wrote: [false; 2],
            kept: [false; 2],
            looked: 0,
            had: pc.levels.map(|level| vec![level]),
            exact: true,
            steps: vec![format!("{case:?}")],
            pc,
        };
        order.writes_show();
        order
    }

    /// How the volumes written in this launch show.
    fn writes_show(&mut self) {
        let after = |millis| Shows::After(Duration::from_millis(millis));
        self.shows = self.random.one_of(&[
            Shows::AtOnce,
            Shows::AtOnce,
            after(300),
            after(3000),
            Shows::Never,
        ]);
        match self.shows {
            Shows::AtOnce => {}
            Shows::After(_) => self.adapter.audio.delay_volume_writes(),
            Shows::Never => self.adapter.audio.ignore_volume_writes(true),
        }
        self.steps.push(format!("  writes show {:?}", self.shows));
    }

    fn default(&self) -> usize {
        usize::from(self.pc.default == Some(HEADPHONES))
    }

    fn allowed(&self) -> [f64; 2] {
        let default = self.default();
        [0, 1].map(|index| {
            if index == default {
                self.as_default[index]
            } else {
                self.as_other[index]
            }
        })
    }

    fn passes(&mut self, time: Duration) -> Result<(), String> {
        let mut passed = Duration::ZERO;
        loop {
            let now = levels(&mut self.adapter);
            for (had, now) in self.had.iter_mut().zip(now) {
                if !had.contains(&now) {
                    had.push(now);
                }
            }
            self.notes_folds(now);
            let allowed = self.allowed();
            if let Some(louder) = louder(&mut self.adapter, allowed) {
                return Err(format!("{louder}, {passed:?} into the last step"));
            }
            if passed >= time {
                return Ok(());
            }
            ticks(&mut self.adapter, self.shows);
            passed += TICK;
        }
    }

    fn notes_folds(&mut self, now: [f32; 2]) {
        let default = self.default();
        let output = OUTPUTS[default];
        let writes = self.adapter.audio.volume_record().writes();
        // The other one gets the level it had in AudioSync back, which is no fold (S472).
        let folds =
            |write: &VolumeWrite| matches!(write, VolumeWrite::Level { id, .. } if id == output);
        if writes[self.looked..].iter().any(folds) {
            self.folded[default] = true;
            self.wrote[default] = true;
            self.kept[default] = false;
        }
        self.looked = writes.len();
        // One at the level its row left it with has nothing to write.
        let own = position_db(f64::from(now[default]) * 100.0);
        self.folded[default] |= self.plays && own <= self.as_default[default] + ROUNDED_DB;
    }

    /// The computer lost a volume that no record holds and is at the older one
    /// in `now`, as if he had raised it himself: the others follow (S506).
    fn rises(&mut self, index: usize, from: f32, now: [f32; 2]) {
        let db = |level: f32| position_db(f64::from(level) * 100.0);
        let up = db(now[index]) - db(from);
        let highest = [0, 1].map(|index| db(now[index]) + position_db(self.row(index)));
        let raised = |had: f64, index: usize| {
            let had = if from > 0.0 { had + up } else { highest[index] };
            had.min(highest[index])
        };
        self.as_default[index] = raised(self.as_default[index], index);
        self.as_other[index] = raised(self.as_other[index], index);
        let other = 1 - index;
        if index == self.default() {
            self.as_other[other] = raised(self.as_other[other], other);
            if !self.folded[other] {
                self.as_default[other] = self.as_other[other];
            }
        }
        self.exact = false;
    }

    /// Every write has shown or never will.
    fn settles(&mut self) -> Result<(), String> {
        self.passes(SETTLED)?;
        let default = self.default();
        self.folded[default] = true;
        let (now, had) = (heard(&mut self.adapter)[default], self.as_default[default]);
        // A row's last percent is a coarse step that nobody hears.
        if self.exact && now.max(-90.0) < had.max(-90.0) - ROUNDED_DB {
            return Err(format!("quieter: {now:.2} dB, not {had:.2}"));
        }
        Ok(())
    }

    fn moves(&mut self) -> Result<(), String> {
        self.settles()?;
        let default = self.default();
        let to: f32 = self.random.one_of(&[0.0, 0.05, 0.1, 0.3, 0.5, 0.8, 1.0]);
        self.steps.push(format!("  the volume to {to}"));
        let (from, before) = (levels(&mut self.adapter)[default], heard(&mut self.adapter));
        if from == to {
            return Ok(());
        }
        let row = self.row(default);
        self.as_default[default] = position_db(f64::from(to) * 100.0) + position_db(row);
        self.as_other[default] = self.as_default[default];
        let output = OUTPUTS[default];
        self.adapter.audio.set_output_level(output, to);
        self.adapter.audio.follow_volumes();
        for _ in 0..10 {
            ticks(&mut self.adapter, self.shows);
        }
        let other = 1 - default;
        let now = heard(&mut self.adapter)[other];
        // After an old master of 0 the first move brings the others in.
        let comes_in = self.from_zero && before[other] == f64::NEG_INFINITY;
        if to < from && !comes_in && now > before[other] + SLACK_DB {
            return Err(format!("{now:.2} dB after a move down from {before:.2?}"));
        }
        self.as_other[other] = now;
        // Left at 0, the last gain above it counts for the next one (S506).
        if !self.folded[other] && to > 0.0 {
            self.as_default[other] = now;
        }
        self.exact = true;
        self.passes(TICK)
    }

    fn row(&self, index: usize) -> f64 {
        let state = self.adapter.snapshot();
        state.speaker(&key(OUTPUTS[index])).expect("listed").volume
    }

    fn sets_a_row(&mut self) -> Result<(), String> {
        let index = self.random.below(2);
        let row = self.row(index);
        let to = (row * self.random.one_of(&[0.5, 0.8])).round();
        if to < 5.0 {
            return Ok(());
        }
        self.steps.push(format!("  {} to {to}", OUTPUTS[index]));
        for had in [&mut self.as_default[index], &mut self.as_other[index]] {
            *had += position_db(to) - position_db(row);
        }
        self.adapter.set_speaker_volume(&key(OUTPUTS[index]), to);
        self.passes(TICK)
    }

    fn picks_another(&mut self) -> Result<(), String> {
        let to = OUTPUTS[1 - self.default()];
        self.steps.push(format!("  the default to {to}"));
        self.pc.default = Some(to);
        self.adapter.audio.set_default_output(to);
        self.adapter.poll();
        self.passes(TICK)
    }

    fn is_killed(&mut self, power: bool) -> Result<(), String> {
        if self.random.coin() {
            while self.adapter.audio.apply_late_write() {}
        }
        let mut left = levels(&mut self.adapter);
        for (had, left) in self.had.iter_mut().zip(left) {
            if !had.contains(&left) {
                had.push(left);
            }
        }
        if power {
            self.pc.boot += 1;
            let was = left;
            for (index, had) in self.had.iter_mut().enumerate() {
                let back = self.random.one_of(had);
                // The computer itself made it quieter.
                self.exact &= back >= left[index];
                (left[index], *had) = (back, vec![back]);
            }
            let records = self.adapter.audio.folds_to_save().records;
            for index in [0, 1] {
                let unseen = !self.wrote[index] || self.kept[index];
                if left[index] > was[index] && unseen && !records.contains_key(OUTPUTS[index]) {
                    self.rises(index, was[index], left);
                }
                self.kept[index] |= left[index] == was[index];
            }
        }
        let what = if power { "a power cut" } else { "a kill" };
        self.steps.push(format!("  {what} leaves {left:?}"));
        self.pc.levels = left;
        self.adapter = self.pc.launch();
        self.looked = 0;
        self.plays = false;
        self.writes_show();
        self.passes(Duration::ZERO)
    }

    fn step(&mut self) -> Result<(), String> {
        let event = self.random.below(12);
        match event {
            0..=3 if !self.plays => {
                self.steps.push("  a start".to_owned());
                self.plays = true;
                plays(&mut self.adapter, true);
                self.passes(TICK)
            }
            0 => {
                self.steps.push("  a stop".to_owned());
                self.plays = false;
                plays(&mut self.adapter, false);
                self.passes(TICK)
            }
            1 | 2 if self.plays => self.moves(),
            3 if self.plays => self.sets_a_row(),
            4 if self.plays && !self.from_zero => self.picks_another(),
            5 | 6 => self.is_killed(false),
            7 | 8 => self.is_killed(true),
            9 if self.plays => {
                self.steps.push("  it settles".to_owned());
                self.settles()
            }
            _ => {
                let time = self.random.one_of(&[100, 400, 700, 2000]);
                self.steps.push(format!("  {time} ms"));
                self.passes(Duration::from_millis(time))
            }
        }
    }
}

// covers: S502, S506, S545
#[test]
fn no_random_order_of_kills_power_cuts_and_moves_plays_louder_or_folds_twice() {
    const ORDERS: u64 = 400;
    let mut wrong = Vec::new();
    for seed in 0..ORDERS {
        for untagged in [true, false] {
            let mut order = Order::new(seed, untagged);
            let played = (0..16).try_for_each(|_| order.step());
            if let Err(error) = played {
                wrong.push((order.steps.len(), format!("{:#?}\n{error}", order.steps)));
            }
        }
    }
    wrong.sort();
    for (_, order) in wrong.iter().take(1000) {
        eprintln!("{order}");
    }
    let wrong = wrong.len();
    assert_eq!(wrong, 0, "of {} orders", 2 * ORDERS);
}
