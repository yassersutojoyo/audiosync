//! The record of a fold (S545): saved before the fold writes its output's
//! volume, confirmed once that shows, and kept until a restart kept it too.
//! The core decides every step.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use audiosync_core::policy::system_volume::{
    Arrival, Boot, FoldRecord, Level, Lower, Master, MasterModel, NextStart, Offset, SavedMaster,
    Step, master_for_gain,
};

use super::{Controller, Driver, Live, MasterReading, SystemMaster, label};
use crate::audio::backend::BackendError;
use crate::audio::system_master::{FoldsToSave, StoredFold, StoredMaster, row_before};

/// A record and what this run knows of it.
pub(super) struct Recorded {
    fold: StoredFold,
    state: State,
}

enum State {
    /// From the file, until the level its output reads decides.
    Undecided(Option<Stand>),
    /// Of this run, until its output shows what the fold came to.
    Waits(Box<Waiting>),
    /// Confirmed and decided, with the followed level it was last updated at.
    Kept(Option<Level>),
}

/// What an output has read since the launch.
#[derive(Clone, Copy)]
struct Stand {
    first: Level,
    now: Level,
    since: Duration,
    step: Step,
    /// The level a lost 0 was asked for again over.
    again: Option<Level>,
}

struct Waiting {
    /// The level right before the write.
    over: Level,
    /// The master right before the fold, and AudioSync's own.
    before: (Option<StoredMaster>, f64),
    /// The output's row before the fold and after it.
    row: (f64, f64),
}

const UNREADABLE: Level = Level {
    position: 1.0,
    db: f64::NEG_INFINITY,
};

impl SystemMaster {
    pub(in crate::audio::controller) fn restore_folds(
        &mut self,
        folds: BTreeMap<String, StoredFold>,
    ) {
        let undecided = |fold| Recorded {
            fold,
            state: State::Undecided(None),
        };
        self.records = folds
            .into_iter()
            .map(|(output, fold)| (output, undecided(fold)))
            .collect();
        self.lost.clear();
        self.check_soon();
    }

    fn waiting(&self, output: &str) -> Option<&Waiting> {
        match &self.records.get(output)?.state {
            State::Waits(waiting) => Some(waiting),
            _ => None,
        }
    }

    fn is_undecided(&self, output: &str) -> bool {
        let record = self.records.get(output);
        record.is_some_and(|record| matches!(record.state, State::Undecided(_)))
    }

    /// `output` is folded now through another jack than its unconfirmed record's,
    /// or isn't asked for the record's level again.
    pub(super) fn drop_unconfirmed(&mut self, output: &str) {
        let unconfirmed = |record: &Recorded| record.fold.seen.is_none();
        if self.is_undecided(output) && self.records.get(output).is_some_and(unconfirmed) {
            self.records.remove(output);
        }
    }

    /// The records that aren't through, whose outputs may need a gain.
    pub(super) fn open_records(&self) -> Vec<String> {
        let open = self
            .records
            .iter()
            .filter(|(_, record)| !matches!(record.state, State::Kept(_)));
        open.map(|(output, _)| output.clone()).collect()
    }

    /// A fold that waits took `output`'s row from `last` to `row`.
    pub(super) fn fold_gives(&mut self, output: &str, last: f64, row: f64) {
        if let Some(record) = self.records.get_mut(output)
            && let State::Waits(waiting) = &mut record.state
        {
            let given = &mut waiting.row.1;
            if *given == last {
                *given = row;
            } else if last > 0.0 {
                *given *= row / last;
            }
        }
    }
}

impl<D: Driver> Controller<D> {
    /// The master as it stands, and AudioSync's own.
    fn master_now(&self) -> (Option<StoredMaster>, f64) {
        let state = &self.system_master;
        let master = state.stored().map(|stored| StoredMaster {
            in_app: Some(self.master_for_older()),
            ..stored
        });
        let number = (master.as_ref())
            .and_then(|stored| stored.in_app)
            .unwrap_or(state.in_app);
        (master, number)
    }

    /// What the settings file gets: everything from before a fold that still
    /// waits, with its record.
    pub(in crate::audio::controller) fn saved_folds(&self) -> FoldsToSave {
        let state = &self.system_master;
        let (mut master, mut number) = self.master_now();
        // The output before it may have been left before its own fold showed.
        for _ in 0..state.records.len() {
            let output = master.as_ref().and_then(|stored| stored.output.as_ref());
            let Some(waiting) = output.and_then(|output| state.waiting(output)) else {
                break;
            };
            (master, number) = waiting.before.clone();
        }
        if let Some(master) = &mut master {
            master
                .folded
                .retain(|output| state.waiting(output).is_none());
        }
        let mut folds = FoldsToSave {
            master,
            number,
            records: BTreeMap::new(),
            waiting: BTreeMap::new(),
        };
        for (output, record) in &state.records {
            let mut fold = record.fold.clone();
            let own = state.waiting(output).map(|waiting| waiting.row);
            if fold.seen.is_none() {
                let row = self.policy.settings(output).volume;
                fold.row = own.map_or(row, |own| row_before(own, row));
                fold.master = number;
            }
            if let Some(own) = own {
                folds.waiting.insert(output.clone(), own);
            }
            folds.records.insert(output.clone(), fold);
        }
        folds
    }

    /// [`Self::saved_folds`] right before a fold's write: speakers that wait for
    /// the user's next move wait after a kill too (S506).
    fn folds_before_write(&self) -> FoldsToSave {
        let mut folds = self.saved_folds();
        if let Some(master) = &mut folds.master {
            master.silent |= self.others_held();
        }
        folds
    }

    fn others_held(&self) -> bool {
        let live = self.system_master.live.as_ref();
        live.is_some_and(|live| live.master.held)
    }

    /// Saves `output`'s record and waits for the disk. False where that fails.
    fn save_record(&mut self, output: &str) -> bool {
        let Some(mut saver) = self.system_master.fold_saver.take() else {
            return true;
        };
        let began = Instant::now();
        let saved = saver(&self.folds_before_write(), output);
        let took = began.elapsed().as_millis();
        self.system_master.fold_saver = Some(saver);
        self.log.log(|| {
            let output = label(&self.names, output);
            match &saved {
                Ok(()) => format!("master: the fold of output {output} saved in {took} ms"),
                Err(error) => format!("master: the fold of output {output} isn't saved: {error}"),
            }
        });
        saved.is_ok()
    }

    /// Saves the fold of `arrival` before its write of `asked` over `over`. One
    /// asked for `again` has its record in the file.
    pub(super) fn fold_begins(
        &mut self,
        output: &str,
        arrival: &Arrival,
        asked: Level,
        over: Level,
        again: bool,
    ) -> bool {
        let number = self.folds_before_write().number;
        let row = self.policy.settings(output).volume;
        // The last output's own fold may still be kept while this one waits.
        let mut before = self.master_now();
        if let (Some(master), own) = &mut before {
            master.silent |= self.others_held();
            // The last output may still read the level from before its fold.
            if let Some(gain) = master.gain_db.filter(|_| master.system_volume) {
                *own = own.min(master_for_gain(gain));
                master.in_app = Some(*own);
            }
        }
        let waits = State::Waits(Box::new(Waiting {
            over,
            before,
            row: (row, row),
        }));
        // Another record may be there, of the output's other jack.
        if again && let Some(record) = self.system_master.records.get_mut(output) {
            record.state = waits;
            return true;
        }
        let port = self.system_master.port.clone();
        let record = Recorded {
            fold: StoredFold::new(arrival.record(asked, number), port),
            state: waits,
        };
        self.system_master.records.insert(output.to_owned(), record);
        let saved = self.save_record(output);
        if !saved {
            self.system_master.records.remove(output);
        }
        saved
    }

    /// The fold's one write (S502), and the level it took.
    pub(super) fn write_fold(&mut self, output: &str, lower: Lower, over: Level) -> Option<Level> {
        let written = self.driver.lower_endpoint(output, lower, over);
        self.log.log(|| {
            format!(
                "master: output {} folded from {:.2} dB: {}",
                label(&self.names, output),
                over.db,
                match &written {
                    Ok(level) => format!("now {:.2} dB", level.db),
                    Err(error) => format!("failed: {error}"),
                }
            )
        });
        // A refused 0 never shows, and the others are silent without it.
        let refused = |error: &BackendError| !matches!(error, BackendError::NotResponding);
        if lower == Lower::Zero && written.as_ref().is_err_and(refused) {
            self.system_master.records.remove(output);
        }
        written.ok()
    }

    /// Whether `output` is there and plays through the jack of its record.
    pub(super) fn at_its_jack(&self, output: &str) -> bool {
        let Some(record) = self.system_master.records.get(output) else {
            return false;
        };
        let Some(endpoint) = self.present.iter().find(|endpoint| endpoint.id == output) else {
            return false;
        };
        let jacks = (record.fold.port.as_ref()).zip(self.driver.output_port(endpoint));
        jacks.is_none_or(|(before, now)| *before == now)
    }

    /// Whether a launch still has to decide on `output`'s confirmed record.
    pub(super) fn may_have_lost(&self, output: &str) -> bool {
        let confirmed = |record: &Recorded| record.fold.seen.is_some();
        self.next_start(output).is_some()
            && self
                .system_master
                .records
                .get(output)
                .is_some_and(confirmed)
    }

    /// Whether the last session's offset counts from the level last seen on
    /// `output`. Its jack that came back to a stream has one of its own already.
    fn counts_from_seen(&self, output: &str) -> bool {
        let state = &self.system_master;
        let streams = |live: &Live| live.heard.streaming && live.heard.output == output;
        let record = state.records.get(output);
        let port = record.and_then(|record| record.fold.port.as_ref());
        let same = |last: &String| port.is_none_or(|port| port == last);
        let last = state
            .stored
            .as_ref()
            .filter(|stored| stored.system_volume && stored.output.as_deref() == Some(output));
        last.is_some_and(|last| last.port.as_ref().is_none_or(same))
            && !state.live.as_ref().is_some_and(streams)
    }

    /// What an output with a record reads, but for a call's level (S512).
    fn read_recorded(&mut self, output: &str) -> Option<MasterReading> {
        if !self.at_its_jack(output) {
            return None;
        }
        let reading = self.read_master(output, false).ok()?;
        (!reading.hands_free).then_some(reading)
    }

    /// Follows the outputs with a record from the file, and decides on the
    /// confirmed ones once their level has stood.
    pub(super) fn decide_folds(&mut self) {
        for output in self.system_master.open_records() {
            if !self.system_master.is_undecided(&output) {
                continue;
            }
            let Some(MasterReading { level, step, .. }) = self.read_recorded(&output) else {
                continue;
            };
            let now = self.driver.awake_clock();
            let Some(Recorded {
                fold,
                state: State::Undecided(stand),
            }) = self.system_master.records.get_mut(&output)
            else {
                continue;
            };
            let stand = stand.get_or_insert(Stand {
                first: level,
                now: level,
                since: now,
                step,
                again: None,
            });
            if stand.now != level {
                (stand.now, stand.since) = (level, now);
            }
            let record = fold.record();
            let kept = match stand.again {
                Some(over) => record.confirmed(over, level),
                None => Some(record.moved(level)),
            };
            let asked = stand.again.is_some();
            let next = if asked {
                NextStart::Keeps
            } else {
                self.next_start(&output).unwrap_or(NextStart::Waits)
            };
            let Some(kept) = kept.filter(|_| record.seen.is_some()) else {
                continue;
            };
            match next {
                NextStart::Waits | NextStart::Settles | NextStart::AsksAgain => continue,
                NextStart::Goes => {
                    self.system_master.records.remove(&output);
                }
                NextStart::Keeps | NextStart::Lost => self.keep(&output, kept, None),
            }
            if next == NextStart::Lost {
                self.lose_volume(&output, record, level);
            }
            self.log.log(|| {
                let output = label(&self.names, &output);
                format!(
                    "master: output {output} reads {:.2} dB after its fold: {next:?}",
                    level.db
                )
            });
            self.system_master.check_soon();
            self.hold_down();
            self.apply_gain(&output);
        }
    }

    /// `record` is `output`'s from now on, seen in this boot.
    fn keep(&mut self, output: &str, record: FoldRecord, at: Option<Level>) {
        let boot = self.driver.boot();
        if let Some(recorded) = self.system_master.records.get_mut(output) {
            recorded.fold.keep(record, boot);
            recorded.state = State::Kept(at);
        }
    }

    /// The computer is back at `now`, above the level last seen: the rows take
    /// the way down, and the others keep their gain.
    fn lose_volume(&mut self, output: &str, record: FoldRecord, now: Level) {
        let row = self.policy.settings(output).volume;
        self.gives_row(output, record.lost_row(row, now));
        let counts = self.counts_from_seen(output);
        let state = &mut self.system_master;
        if let Some(stored) = state.stored.as_mut().filter(|_| counts) {
            stored.keep(record.lost_master(stored.saved(), now));
        }
        state.lost.push((output.to_owned(), record, now));
    }

    /// What a start does with the record from the file on `output`.
    fn next_start(&self, output: &str) -> Option<NextStart> {
        if !self.at_its_jack(output) {
            return None;
        }
        let Recorded { fold, state } = self.system_master.records.get(output)?;
        let State::Undecided(stand) = state else {
            return None;
        };
        let Some(stand) = stand else {
            return Some(NextStart::Waits);
        };
        let stood = self.driver.awake_clock().saturating_sub(stand.since);
        let record = fold.record();
        if record.seen.is_none() {
            return Some(record.reads([], stand.now, stood, stand.step));
        }
        if stand.again.is_some() {
            return Some(NextStart::Waits);
        }
        let boots = self.driver.boot().zip(fold.boot.as_ref());
        let boot = boots.map_or(Boot::Unknown, |(now, saved)| now.after(saved));
        Some(record.at_launch(stand.first, stand.now, stood, boot, stand.step))
    }

    /// Whether the stream's start on `output` waits for its record. Until then
    /// nothing plays louder than it did before AudioSync ended.
    pub(super) fn waits_for_fold(&mut self, output: &str) -> bool {
        self.decide_folds();
        let Some(next) = self.next_start(output) else {
            return false;
        };
        let Some(reading) = self.read_recorded(output) else {
            return false;
        };
        let Some(record) = self.system_master.records.get(output) else {
            return false;
        };
        let record = record.fold.record();
        match next {
            NextStart::Waits => {}
            NextStart::AsksAgain if record.seen.is_some() => {
                self.ask_for_0_again(output, reading.level);
            }
            _ => return false,
        }
        let arrival = self.arrival(output, reading);
        let own = self.counts_from_seen(output);
        let held = self.others_held();
        let state = &mut self.system_master;
        let saved = state.kept();
        let gain_db = match record.seen {
            None => {
                record
                    .arrival(arrival)
                    .record(record.asked, record.master)
                    .gain_db
            }
            Some(seen) if seen.position <= 0.0 => f64::NEG_INFINITY,
            Some(seen) if own => {
                // Turned down since, they follow at once.
                let now = Some(reading.level).filter(|now| now.db.is_finite() && now.db < seen.db);
                let master = Master {
                    model: MasterModel::SystemVolume,
                    level: now.unwrap_or(seen),
                    offset: saved.offset,
                    muted: false,
                    held: false,
                };
                master.saved(saved).gain_db
            }
            Some(_) => saved.gain_db,
        };
        // A last output muted or at 0 keeps the others silent here too (S506).
        let left_silent = saved.silent || held || state.goes_silent(output, true);
        let silent = left_silent || reading.muted || reading.level.position <= 0.0;
        state.starting = Some(output.to_owned());
        state.check_soon();
        // Its remembered level isn't written to it either (S494).
        self.local_volumes.master_takes(output);
        self.policy.set_driven(Some((output.to_owned(), 100.0)));
        self.hold_down();
        self.set_others_master(if silent {
            0.0
        } else {
            master_for_gain(gain_db)
        });
        true
    }

    /// The computer lost a 0, which no row carries.
    fn ask_for_0_again(&mut self, output: &str, over: Level) {
        let Some(Recorded {
            fold,
            state: State::Undecided(Some(stand)),
        }) = self.system_master.records.get_mut(output)
        else {
            return;
        };
        stand.again = Some(over);
        let record = FoldRecord {
            found: over,
            ..fold.record()
        };
        fold.keep(record, None);
        if self.save_record(output) {
            self.write_fold(output, Lower::Zero, over);
        }
    }

    /// The record a start on `output` goes on with, and whether it asks for the
    /// same level again. One that doesn't fit the level read goes.
    pub(super) fn resume_record(&mut self, output: &str) -> Option<(FoldRecord, bool)> {
        let next = self.next_start(output)?;
        if next == NextStart::Goes {
            self.system_master.records.remove(output);
            return None;
        }
        let record = FoldRecord {
            row: self.policy.settings(output).volume,
            ..self.system_master.records.get(output)?.fold.record()
        };
        (record.seen.is_none()).then_some((record, next == NextStart::AsksAgain))
    }

    /// A start took the fold over from the level `read`, with nothing written.
    pub(super) fn fold_settled(&mut self, output: &str, record: FoldRecord, read: Level) {
        if let Some(kept) = record.confirmed(record.found, read) {
            self.keep(output, kept, None);
        }
    }

    /// The gains that keep the outputs of [`SystemMaster::open_records`] where
    /// they were.
    pub(super) fn record_gains(&mut self) -> BTreeMap<String, f64> {
        let mut gains = BTreeMap::new();
        for output in self.system_master.open_records() {
            let level = self.read_recorded(&output).map(|reading| reading.level);
            let there = self.at_its_jack(&output);
            let listed = self.present.iter().any(|endpoint| endpoint.id == output);
            let state = &self.system_master;
            let Some(record) = state.records.get(&output) else {
                continue;
            };
            let fold = record.fold.record();
            let starts = state.starting.as_ref() == Some(&output);
            let gain_db = match &record.state {
                // It may come back at any level, and is read only then.
                State::Undecided(_) if !listed => f64::NEG_INFINITY,
                State::Undecided(_) if there && (starts || fold.seen.is_some()) => {
                    fold.wait_gain_db(level.unwrap_or(UNREADABLE))
                }
                // The others' gain is on it already.
                State::Undecided(_) if there => {
                    let now = level.unwrap_or(UNREADABLE);
                    (fold.found.db - now.db).min(0.0)
                }
                State::Waits(waiting)
                    if fold.asked.position <= 0.0
                        && level
                            .is_none_or(|level| fold.confirmed(waiting.over, level).is_none()) =>
                {
                    f64::NEG_INFINITY
                }
                _ => 0.0,
            };
            gains.insert(output, 10f64.powf(gain_db / 20.0));
        }
        gains
    }

    /// Confirms the records whose outputs show what their folds came to, and
    /// updates the others' last levels seen, where the app follows them.
    pub(in crate::audio::controller) fn keep_folds(&mut self) {
        let outputs: Vec<String> = self.system_master.records.keys().cloned().collect();
        for output in outputs {
            let followed = self.followed_level(&output);
            let state = &self.system_master;
            let written = state.written_to.as_ref() == Some(&output);
            let asked = written && state.asked.is_some_and(|asked| !asked.shown);
            let (known, fold) = match state.records.get(&output) {
                Some(Recorded {
                    state: State::Kept(at),
                    ..
                }) => (*at == followed, None),
                Some(Recorded {
                    state: State::Waits(_),
                    ..
                }) => (false, state.fold.filter(|fold| written && !fold.closed)),
                _ => continue,
            };
            if known || asked || state.holds.contains_key(&output) {
                continue;
            }
            let Some(MasterReading { level, .. }) = self.read_recorded(&output) else {
                continue;
            };
            if fold.is_some_and(|fold| !fold.is_through(level)) {
                continue;
            }
            let Some(recorded) = self.system_master.records.get_mut(&output) else {
                continue;
            };
            let record = recorded.fold.record();
            match &mut recorded.state {
                State::Waits(waiting) => {
                    if let Some(kept) = record.confirmed(waiting.over, level) {
                        self.keep(&output, kept, followed);
                        self.anchor_before(&output, level);
                        self.hold_down();
                        self.apply_gain(&output);
                    }
                }
                State::Kept(at) => {
                    *at = followed;
                    let moved = record.moved(level);
                    if moved != record {
                        self.keep(&output, moved, followed);
                    }
                }
                State::Undecided(_) => {}
            }
        }
    }

    /// The fold of `output` is kept at `level`. Another output's fold that began
    /// meanwhile has the others' gain counted from there too.
    fn anchor_before(&mut self, output: &str, level: Level) {
        for recorded in self.system_master.records.values_mut() {
            if let State::Waits(waiting) = &mut recorded.state
                && let Some(master) = &mut waiting.before.0
                && master.output.as_deref() == Some(output)
                && let Some(gain) = master.gain_db.filter(|_| level.position > 0.0)
            {
                master.keep(SavedMaster {
                    offset: Offset {
                        k_db: gain.min(0.0) - level.db,
                        anchor_db: level.db,
                    },
                    position: level.position,
                    db: Some(level.db),
                    ..master.saved()
                });
            }
        }
    }

    /// `output`'s own volume as the app follows it anyway.
    fn followed_level(&self, output: &str) -> Option<Level> {
        let live = self.system_master.live.as_ref().filter(|live| {
            live.heard.output == output && live.master.model == MasterModel::SystemVolume
        });
        live.map(|live| live.master.level).or_else(|| {
            let position = self.device_volumes.reading(output)?.volume?;
            Some(Level { position, db: 0.0 })
        })
    }
}
