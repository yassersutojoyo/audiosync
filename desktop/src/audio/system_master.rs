//! The master as the default output's system volume: what the settings file
//! keeps of it and what the windows show (S493 to S507). The decisions are
//! the core's (`audiosync_core::policy::system_volume`), and
//! `controller/system_master.rs` reads and writes the volumes.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use audiosync_core::policy::system_volume::{
    Arrival, Boot, FoldRecord, Level, MasterModel, Offset, SavedMaster, master_for_gain,
    position_db,
};
use serde::{Deserialize, Serialize};

/// What the settings file keeps (S506). A file from before the update has
/// none at all; a fresh install has one without an `output`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredMaster {
    /// The default output the rest belongs to, by endpoint ID.
    pub output: Option<String>,
    /// The jack or port it played through, where the system says.
    pub port: Option<String>,
    /// Its volume was the master (S493), rather than a gain of AudioSync's.
    pub system_volume: bool,
    pub k_db: f64,
    pub anchor_db: f64,
    /// The other speakers' gain at the last position above 0, none while it
    /// isn't known.
    pub gain_db: Option<f64>,
    /// 0 to 1.
    pub position: f64,
    /// D(v) at that position, which tells levels above 100 % apart on Linux;
    /// none in a file from before it was kept.
    pub db: Option<f64>,
    pub silent: bool,
    /// Saved before the fold's write was read back, which a device may have
    /// rounded (S502).
    pub fold_unread: bool,
    /// The outputs whose row was folded into their system volume (S502).
    pub folded: BTreeSet<String>,
    /// The one-time notice was shown (S507).
    pub notice_shown: bool,
    pub unmute: UnmuteLevels,
    /// AudioSync's own master as this file has it, 0 to 100, where an older
    /// version may play the other speakers: another value there at the next
    /// start is an older version's (S516).
    pub in_app: Option<f64>,
}

/// The system volume's last levels, 0 to 100, for unmuting at 0 (S493).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnmuteLevels {
    /// By output, and port where it has one.
    pub outputs: BTreeMap<String, f64>,
    /// On any output.
    pub last: Option<f64>,
}

impl StoredMaster {
    pub fn saved(&self) -> SavedMaster {
        SavedMaster {
            offset: Offset {
                k_db: self.k_db,
                anchor_db: self.anchor_db,
            },
            gain_db: self.gain_db.unwrap_or(f64::NEG_INFINITY),
            position: self.position,
            db: self.db,
            silent: self.silent,
        }
    }

    pub fn keep(&mut self, saved: SavedMaster) {
        self.k_db = saved.offset.k_db;
        self.anchor_db = saved.offset.anchor_db;
        self.gain_db = saved.gain_db.is_finite().then_some(saved.gain_db);
        self.position = saved.position;
        self.db = saved.db;
        self.silent = saved.silent;
        self.fold_unread = false;
    }

    /// Counts `fold` as through before the output shows it (S502). Whether
    /// the others are silent stays as it is now, unless it goes to 0.
    pub fn keep_through(&mut self, fold: &RowFold) {
        let silent = self.silent || fold.read_back.is_some_and(|level| level.position <= 0.0);
        if let Some(settled) = fold.arrival.settle(fold.read_back) {
            self.keep(settled.saved);
            self.silent = silent;
            self.fold_unread = true;
        }
    }

    /// Without the values no session can have written.
    #[must_use]
    pub fn clamped(mut self) -> StoredMaster {
        if !self.k_db.is_finite() || !self.anchor_db.is_finite() {
            (self.k_db, self.anchor_db) = (0.0, 0.0);
        }
        self.gain_db = self.gain_db.filter(|gain| gain.is_finite());
        self.db = self.db.filter(|db| db.is_finite());
        self.position = if self.position.is_finite() {
            self.position.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let level = |level: &f64| (0.0..=100.0).contains(level);
        self.unmute.outputs.retain(|_, kept| level(kept));
        self.unmute.last = self.unmute.last.filter(level);
        self.in_app = self.in_app.filter(level);
        self
    }
}

/// An output's fold (S502), for its rows in the presets (S516).
#[derive(Clone, Debug, PartialEq)]
pub struct RowFold {
    pub output: String,
    pub arrival: Arrival,
    pub read_back: Option<Level>,
    /// The output's own row before and after it.
    pub own: (f64, f64),
}

impl RowFold {
    pub fn row(&self, row: f64) -> f64 {
        self.arrival.preset_row(row, self.read_back)
    }

    /// What a preset's `row` is with this level after `last`, the same fold at
    /// another one. `before`: its row from before the fold, if it was there.
    pub fn row_after(&self, last: &RowFold, before: Option<f64>, row: f64) -> f64 {
        let level = |fold: &RowFold| fold.read_back.unwrap_or(fold.arrival.found);
        match before {
            // It goes on matching what the user gave the output since (S253).
            _ if row == self.own.0 && row != last.own.1 => self.own.1,
            Some(before) if last.row(before) == row => self.row(before),
            _ => self.arrival.moved_row(row, level(last), level(self)),
        }
    }

    /// Whether this is `last` again, with the level a device showed later.
    pub fn repeats(&self, last: &RowFold) -> bool {
        self.output == last.output && self.arrival == last.arrival
    }
}

/// The core's [`FoldRecord`] as the settings file keeps it (S545).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredFold {
    /// The jack or port the output played through, where the system says.
    pub port: Option<String>,
    pub found: StoredLevel,
    pub asked: StoredLevel,
    /// None while it isn't known.
    pub gain_db: Option<f64>,
    pub fell_db: f64,
    pub row: f64,
    pub master: f64,
    pub seen: Option<StoredLevel>,
    /// The boot `seen` was read in, where the system says.
    pub boot: Option<BootStamp>,
}

/// A [`Level`], without a dB at position 0.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredLevel {
    pub position: f64,
    pub db: Option<f64>,
}

impl From<Level> for StoredLevel {
    fn from(level: Level) -> StoredLevel {
        StoredLevel {
            position: level.position,
            db: level.db.is_finite().then_some(level.db),
        }
    }
}

impl From<StoredLevel> for Level {
    fn from(stored: StoredLevel) -> Level {
        Level {
            position: stored.position,
            db: stored.db.unwrap_or(f64::NEG_INFINITY),
        }
    }
}

impl StoredFold {
    pub fn new(record: FoldRecord, port: Option<String>) -> StoredFold {
        StoredFold {
            port,
            found: record.found.into(),
            asked: record.asked.into(),
            gain_db: record.gain_db.is_finite().then_some(record.gain_db),
            fell_db: record.fell_db,
            row: record.row,
            master: record.master,
            seen: record.seen.map(StoredLevel::from),
            boot: None,
        }
    }

    pub fn record(&self) -> FoldRecord {
        FoldRecord {
            found: self.found.into(),
            asked: self.asked.into(),
            gain_db: self.gain_db.unwrap_or(f64::NEG_INFINITY),
            fell_db: self.fell_db,
            row: self.row,
            master: self.master,
            seen: self.seen.map(Level::from),
        }
    }

    /// Goes on as `record`, whose last level seen is of `boot`.
    pub fn keep(&mut self, record: FoldRecord, boot: Option<BootStamp>) {
        *self = StoredFold {
            boot,
            ..StoredFold::new(record, self.port.take())
        };
    }
}

/// A boot of the computer (S545).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum BootStamp {
    /// The system's own name for it.
    Id(String),
    /// Where it has none: how long it had run, and when it began by the clock.
    Clock { uptime_ms: u64, began_ms: u64 },
}

/// How far apart the clock may put the beginning of one boot, in ms.
const SAME_BOOT_MS: u64 = 5000;

impl BootStamp {
    pub fn by_clock(uptime: Duration, now: SystemTime) -> BootStamp {
        let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let now = now.duration_since(UNIX_EPOCH).unwrap_or_default();
        BootStamp::Clock {
            uptime_ms: ms(uptime),
            began_ms: ms(now.saturating_sub(uptime)),
        }
    }

    /// This boot against the `saved` one. A clock that was set in between never
    /// makes a later boot the same.
    pub fn after(&self, saved: &BootStamp) -> Boot {
        match (saved, self) {
            (BootStamp::Id(saved), BootStamp::Id(now)) if saved == now => Boot::Same,
            (BootStamp::Id(_), BootStamp::Id(_)) => Boot::Later,
            (
                BootStamp::Clock {
                    uptime_ms: ran,
                    began_ms: began,
                },
                BootStamp::Clock {
                    uptime_ms,
                    began_ms,
                },
            ) => {
                if uptime_ms < ran {
                    Boot::Later
                } else if began.abs_diff(*began_ms) <= SAME_BOOT_MS {
                    Boot::Same
                } else {
                    Boot::Unknown
                }
            }
            _ => Boot::Unknown,
        }
    }
}

/// What the settings file keeps of the master and the folds. While a fold
/// waits for its output, that is everything from before it, and its record
/// (S545).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FoldsToSave {
    pub master: Option<StoredMaster>,
    /// AudioSync's own master, 0 to 100.
    pub number: f64,
    /// By output.
    pub records: BTreeMap<String, StoredFold>,
    /// The rows before and after the folds that wait, by output.
    pub waiting: BTreeMap<String, (f64, f64)>,
}

/// `row` as it is saved while a fold waits that took its output's from
/// `before` to `after`: one the user moved since is moved as far from before.
pub fn row_before((before, after): (f64, f64), row: f64) -> f64 {
    if row == after {
        before
    } else {
        master_for_gain(position_db(row) + position_db(before) - position_db(after))
    }
}

/// Writes the record of one output's fold to the settings file, with what the
/// file keeps meanwhile, and answers once the disk has it.
pub type FoldSaver = Box<dyn FnMut(&FoldsToSave, &str) -> Result<(), String> + Send>;

/// Why speakers are silent at the master's doing, the first that applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MasterSilence {
    #[default]
    None,
    /// The computer is muted.
    Muted,
    /// The computer's volume is 0.
    Zero,
    /// Every speaker but the default output waits for the next volume move
    /// or unmute (S506).
    Held,
}

/// The one-time notice (S507).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MasterNotice {
    /// The master reads `now` instead of `before`, 0 to 100.
    LowerNumber {
        before: f64,
        now: f64,
    },
    Muted,
    Zero,
}

/// The master as the windows show it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MasterView {
    /// The master is the system's volume slider, a stand-in's included.
    pub system: bool,
    /// The output whose own volume the master is.
    pub output: Option<String>,
    /// The default output, while its volume can't be read and the master is
    /// AudioSync's own (S505).
    pub own: Option<String>,
    pub silence: MasterSilence,
    /// How far under their rows the other speakers play, in whole dB, while
    /// the master is the system's volume and lets them sound.
    pub others_under_db: Option<i32>,
    pub notice: Option<MasterNotice>,
    /// Another one each time AudioSync itself puts the master on another
    /// number. A slider taken before that counts for nothing (S502).
    pub epoch: u32,
}

impl MasterView {
    /// For the presets, which keep a master only where it is AudioSync's
    /// own.
    pub fn model(&self) -> MasterModel {
        match (self.system, &self.output) {
            (_, Some(_)) => MasterModel::SystemVolume,
            (true, None) => MasterModel::StandInGain,
            (false, None) => MasterModel::InAppMaster,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S506
    #[test]
    fn a_stored_master_comes_back_as_saved_and_an_unknown_gain_stays_unknown() {
        for gain_db in [-12.5, f64::NEG_INFINITY] {
            let saved = SavedMaster {
                offset: Offset {
                    k_db: -3.0,
                    anchor_db: -9.0,
                },
                gain_db,
                position: 0.4,
                db: Some(-23.9),
                silent: true,
            };
            let mut stored = StoredMaster::default();
            stored.keep(saved);
            let text = serde_json::to_string(&stored).unwrap();
            let read: StoredMaster = serde_json::from_str(&text).unwrap();
            assert_eq!(read.clamped().saved(), saved);
        }
    }

    // covers: S545
    #[test]
    fn a_folds_record_comes_back_as_saved() {
        let level = |position: f64| Level {
            position,
            db: position_db(position * 100.0),
        };
        let record = FoldRecord {
            found: level(0.5),
            asked: level(0.0),
            gain_db: f64::NEG_INFINITY,
            fell_db: -1.5,
            row: 25.0,
            master: 0.0,
            seen: Some(level(0.0)),
        };
        let mut stored = StoredFold::new(record, Some("1".to_owned()));
        for boot in [
            BootStamp::Id("a".to_owned()),
            BootStamp::by_clock(Duration::from_secs(60), SystemTime::now()),
        ] {
            stored.keep(record, Some(boot));
            let text = serde_json::to_string(&stored).unwrap();
            let read: StoredFold = serde_json::from_str(&text).unwrap();
            assert_eq!((&read, read.record()), (&stored, record));
            assert_eq!(read.port.as_deref(), Some("1"));
        }
    }

    // covers: S545
    #[test]
    fn a_later_boot_is_never_taken_for_the_same_one() {
        let secs = Duration::from_secs;
        let at = |uptime, clock| BootStamp::by_clock(secs(uptime), UNIX_EPOCH + secs(clock));
        let saved = at(3600, 100_000);
        for (now, boot) in [
            (at(3600, 100_000), Boot::Same),
            // It slept too, and the clock was set by a few seconds.
            (at(90_000, 186_404), Boot::Same),
            (at(90_000, 186_406), Boot::Unknown),
            (at(120, 100_300), Boot::Later),
            // Restarted, and on for longer than the boot before.
            (at(7200, 110_000), Boot::Unknown),
            // The clock was set back in between, or an hour ahead.
            (at(120, 96_520), Boot::Later),
            (at(7200, 106_400), Boot::Unknown),
            (BootStamp::Id("a".to_owned()), Boot::Unknown),
        ] {
            assert_eq!(now.after(&saved), boot, "{now:?}");
        }
        let id = |id: &str| BootStamp::Id(id.to_owned());
        assert_eq!(id("a").after(&id("a")), Boot::Same);
        assert_eq!(id("b").after(&id("a")), Boot::Later);
    }
}
