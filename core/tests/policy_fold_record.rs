//! A fold kept whole or not at all (S545): a computer with one fake output
//! whose AudioSync is killed before and after each of the fold's three steps,
//! and what the next start plays.

use std::time::Duration;

use audiosync_core::policy::system_volume::*;

/// Slack for sums of dB, beside the clause's two decimals.
const SLACK: f64 = 0.005 + 1e-6;

const STOOD: Duration = Duration::from_millis(500);

const SILENT: f64 = f64::NEG_INFINITY;

/// The three steps, each saved or written: the record, the volume, the changes.
const ALL_STEPS: usize = 3;

/// S545's cases: v, the old master, the row, the level asked for, what the
/// output reads then, the row then, and its loudness before and after.
const CASES: &str = "
      1    5  100  none     1    5  -198.06  -198.06
      5    5   25     1     1    6  -192.25  -193.31
     50    0   25     0     0  100     -inf     -inf
     50    5  100     2     2  100   -96.12  -101.94
     50    8  100     4  6.25   64   -83.88   -83.88
     50   70   25     8     8  100   -63.48   -65.81
     50   70  100    35    35  100   -27.36   -27.36
     50   70    0  none    50    0     -inf     -inf
    100    5  100     5     5  100   -78.06   -78.06
    100  100   25    25    25  100   -36.12   -36.12
    100  100  100  none   100  100     0.00     0.00";

/// A line of [`CASES`], positions in percent and loudness in dB.
#[derive(Clone, Copy, Debug)]
struct Case {
    v: f64,
    old_master: f64,
    row: f64,
    asked: Option<f64>,
    reads: f64,
    row_then: f64,
    before: f64,
    after: f64,
}

fn cases() -> impl Iterator<Item = Case> {
    CASES.lines().skip(1).map(|line| {
        let mut cells = line.split_whitespace().map(|cell| cell.parse::<f64>().ok());
        let mut next = || cells.next().expect("eight cells");
        Case {
            v: next().unwrap(),
            old_master: next().unwrap(),
            row: next().unwrap(),
            asked: next(),
            reads: next().unwrap(),
            row_then: next().unwrap(),
            before: next().unwrap(),
            after: next().unwrap(),
        }
    })
}

fn at(percent: f64) -> Level {
    Level {
        position: percent / 100.0,
        db: position_db(percent),
    }
}

fn near(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= SLACK
}

/// What becomes of the fold's write.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Write {
    Shows,
    /// Only at the next start, once AudioSync has read the volume there.
    Late,
    Lost,
}

/// The computer, with what AudioSync has saved on it.
#[derive(Clone, Copy, Debug)]
struct Computer {
    case: Case,
    volume: Level,
    on_its_way: Option<Level>,
    row: f64,
    /// Master's memory, which the first kept fold makes together with its mark.
    master: Option<SavedMaster>,
    record: Option<FoldRecord>,
    boot: u32,
    /// The boot its level was last seen in, as saved with the record.
    seen_in: Option<u32>,
    /// The 5 s are over and the 0 asked for hasn't shown.
    waits: bool,
}

impl Computer {
    fn new(case: Case) -> Computer {
        Computer {
            case,
            volume: at(case.v),
            on_its_way: None,
            row: case.row,
            master: None,
            record: None,
            boot: 1,
            seen_in: None,
            waits: false,
        }
    }

    fn step(&self) -> Step {
        let sixteen = self.case.reads == 6.25;
        Step::Position(if sixteen { 1.0 / 16.0 } else { 0.01 })
    }

    fn arrival(&self) -> Arrival {
        let old_master = Before::Update {
            master: self.case.old_master,
        };
        Arrival {
            before: self.master.map_or(old_master, Before::Same),
            found: self.volume,
            muted: false,
            lowest_db: position_db(1.0),
            folded: self.master.is_some(),
            row: Some(self.row),
            fell_db: 0.0,
        }
    }

    /// A start whose stream takes the output over, killed after `steps`.
    fn start(&mut self, write: Write, steps: usize) {
        self.waits = false;
        let folded = self.master.is_some();
        let record = self
            .record
            .filter(|record| record.counts(self.row, self.case.old_master, folded));
        if let Some(record) = record {
            self.plays_no_louder_until_read(&record);
        }
        self.volume = self.on_its_way.take().unwrap_or(self.volume);
        let arrival = self.arrival();
        let next = record.map(|record| {
            let next = self.next_start(&record, self.volume, STOOD);
            (next, record, record.arrival(arrival))
        });
        let (arrival, record) = match next {
            Some((NextStart::AsksAgain, record, arrival)) => {
                let found = record.seen.map_or(record.found, |_| self.volume);
                (arrival, FoldRecord { found, ..record })
            }
            Some((NextStart::Settles, record, arrival)) => {
                if steps == ALL_STEPS {
                    self.keep(arrival, record.confirmed(record.found, self.volume));
                }
                return;
            }
            Some((NextStart::Lost, record, _)) => {
                if steps == ALL_STEPS {
                    self.row = record.lost_row(self.row, self.volume);
                    let saved = self.master.expect("confirmed with the mark");
                    self.master = Some(record.lost_master(saved, self.volume));
                    self.saw(self.volume);
                }
                return;
            }
            Some((NextStart::Keeps, ..)) => {
                if steps == ALL_STEPS {
                    self.saw(self.volume);
                }
                return;
            }
            Some((NextStart::Waits, ..)) => panic!("{self:?}"),
            Some((NextStart::Goes, ..)) | None => {
                let Some(lower) = arrival.lower() else {
                    if steps == ALL_STEPS {
                        self.record = None;
                        if folded {
                            self.follow();
                        } else {
                            self.keep(arrival, None);
                        }
                    }
                    return;
                };
                let asked = self.asks_for(lower);
                (arrival, arrival.record(asked, self.case.old_master))
            }
        };
        let over = self.volume;
        if steps >= 1 {
            self.record = Some(record);
            self.seen_in = None;
        }
        if steps >= 2 {
            let shown = at(self.case.reads);
            match write {
                Write::Shows => self.volume = shown,
                Write::Late => self.on_its_way = Some(shown),
                Write::Lost => {}
            }
        }
        if steps == ALL_STEPS {
            match record.confirmed(over, self.volume) {
                None => self.waits = true,
                confirmed => self.keep(arrival, confirmed),
            }
        }
    }

    fn next_start(&self, record: &FoldRecord, now: Level, stood: Duration) -> NextStart {
        if record.seen.is_none() {
            return record.reads([], now, stood, self.step());
        }
        let boot = match self.seen_in {
            None => Boot::Unknown,
            Some(boot) if boot == self.boot => Boot::Same,
            Some(_) => Boot::Later,
        };
        record.at_launch(now, now, stood, boot, self.step())
    }

    /// The level the output reads is the last one seen.
    fn saw(&mut self, level: Level) {
        self.record = self.record.map(|record| record.moved(level));
        self.seen_in = Some(self.boot);
        self.follow();
    }

    /// The start takes the volume it finds as the master (S506).
    fn follow(&mut self) {
        let settled = self.arrival().settle(None).expect("a kept fold");
        self.master = Some(settled.saved);
    }

    /// The computer starts again, by a power cut or not, with its volume at `volume`.
    fn restarts(&mut self, volume: Level) {
        self.volume = volume;
        self.on_its_way = None;
        self.boot += 1;
    }

    /// The user moves the volume while AudioSync runs, or before a relaunch.
    fn moves_to(&mut self, percent: f64, relaunched: bool) {
        self.volume = at(percent);
        if relaunched {
            self.start(Write::Shows, ALL_STEPS);
        } else {
            self.saw(self.volume);
        }
    }

    fn asks_for(&self, lower: Lower) -> Level {
        let percent = match lower {
            Lower::Zero => 0.0,
            Lower::To(db) => slider_at_or_below(db, self.volume.position) * 100.0,
        };
        let asked = self.case.asked.expect("nothing to ask for");
        assert!(near(percent, asked), "asked for {percent}: {self:?}");
        at(percent)
    }

    /// The third step: one save with every change of the fold.
    fn keep(&mut self, arrival: Arrival, record: Option<FoldRecord>) {
        let settled = arrival.settle(record.map(|_| self.volume));
        let settled = settled.expect("a level the fold settles on");
        self.row = settled.row.unwrap_or(self.row);
        self.master = Some(settled.saved);
        self.record = record;
        self.seen_in = Some(self.boot);
    }

    /// Until the level has stood, the output may read any it had.
    fn plays_no_louder_until_read(&self, record: &FoldRecord) {
        let row = position_db(self.row);
        let most = record.seen.map_or(self.case.before, |seen| seen.db + row);
        for level in [self.case.v, self.case.reads, 100.0].map(at) {
            let next = self.next_start(record, level, Duration::ZERO);
            assert_eq!(next, NextStart::Waits, "{self:?}");
            let plays = level.db + row + record.wait_gain_db(level);
            assert!(plays <= most + SLACK, "{plays}: {self:?}");
        }
        assert!(near(record.gain_db, position_db(self.case.old_master)));
    }

    /// The default output's loudness and the others' gain at a start.
    fn heard(&self) -> [f64; 2] {
        let output = self.volume.db + position_db(self.row);
        if let Some(record) = self.record.filter(|_| self.waits) {
            return [output + record.wait_gain_db(self.volume), SILENT];
        }
        let settled = self.arrival().settle(None).expect("a kept fold");
        let master = Master {
            model: MasterModel::SystemVolume,
            level: self.volume,
            offset: settled.offset,
            muted: false,
            held: settled.held,
        };
        let others = 20.0 * master.gains().others.log10();
        [output, others]
    }

    fn plays_no_louder_than_before(&self, way: &str) {
        let [output, others] = self.heard();
        let old = position_db(self.case.old_master);
        assert!(others <= old + SLACK, "others {others}, {way}: {self:?}");
        // The row carries a fold no volume showed, no lower than its target.
        let most = if self.volume == at(self.case.v) {
            self.case.before
        } else {
            self.case.after
        };
        assert!(output <= most + SLACK, "output {output}, {way}: {self:?}");
    }
}

// covers: S545, S502
#[test]
fn a_fold_nobody_kills_ends_as_the_clause_says() {
    for case in cases() {
        let mut computer = Computer::new(case);
        computer.start(Write::Shows, ALL_STEPS);
        assert_eq!(computer.volume, at(case.reads), "{case:?}");
        assert_eq!(computer.row, case.row_then, "{case:?}");
        assert_eq!(computer.record.is_some(), case.asked.is_some(), "{case:?}");
        let [output, others] = computer.heard();
        assert!(near(output, case.after), "{output}: {case:?}");
        assert!(near(others, position_db(case.old_master)), "{case:?}");
    }
}

/// `case` once its fold is kept.
fn kept(case: Case) -> Computer {
    let mut computer = Computer::new(case);
    computer.start(Write::Shows, ALL_STEPS);
    computer
}

/// The cases whose fold lowers the volume to a level above 0.
fn lowered() -> impl Iterator<Item = Case> {
    cases().filter(|case| case.asked.is_some_and(|asked| asked > 0.0))
}

// covers: S545, S506
#[test]
fn the_record_stays_until_a_restart_kept_the_volume() {
    for case in cases().filter(|case| case.asked.is_some()) {
        let mut computer = kept(case);
        let before = computer;
        for _ in 0..2 {
            computer.start(Write::Shows, ALL_STEPS);
            assert_eq!(computer.record, before.record, "{case:?}");
        }
        computer.restarts(computer.volume);
        computer.start(Write::Shows, ALL_STEPS);
        assert!(computer.record.is_none(), "{case:?}");
        assert_eq!(computer.volume, before.volume, "{case:?}");
        assert_eq!(computer.row, before.row, "{case:?}");
        assert_eq!(computer.heard(), before.heard(), "{case:?}");
        // Whatever comes after that is his own move.
        computer.restarts(at(90.0));
        computer.start(Write::Shows, ALL_STEPS);
        assert_eq!(computer.row, before.row, "{case:?}");
    }
}

// covers: S545, S506
#[test]
fn a_volume_lost_days_later_plays_no_louder_than_he_had_it() {
    for case in lowered() {
        for moved in [None, Some(3.0), Some(20.0), Some(60.0)] {
            for relaunched in [false, true] {
                for back in [case.v, 90.0] {
                    let way = format!("{moved:?} {relaunched}, back at {back}: {case:?}");
                    let mut computer = kept(case);
                    computer.start(Write::Shows, ALL_STEPS);
                    if let Some(percent) = moved {
                        computer.moves_to(percent, relaunched);
                    }
                    let had = computer;
                    computer.restarts(at(back));
                    computer.start(Write::Shows, ALL_STEPS);
                    assert_eq!(computer.volume, at(back), "nothing is written: {way}");
                    let seen = computer.record.and_then(|record| record.seen);
                    assert_eq!(seen, Some(at(back)), "{way}");
                    for (now, had) in computer.heard().into_iter().zip(had.heard()) {
                        assert!(now <= had + SLACK, "{now} over {had}: {way}");
                    }
                    if back > had.volume.position * 100.0 {
                        let [now, had] = [computer, had].map(|computer| computer.heard());
                        assert!(near(now[0], had[0]) && near(now[1], had[1]), "{way}");
                    }
                }
            }
        }
    }
    // A preset's row goes the same way, and a silent one stays silent.
    let confirmed = confirmed();
    assert!(near(confirmed.lost_row(50.0, at(50.0)), 35.0));
    assert_eq!(confirmed.lost_row(0.0, at(50.0)), 0.0);
}

// covers: S545
#[test]
fn a_raise_by_hand_between_a_restart_and_the_launch_is_quieter_once() {
    for case in lowered() {
        let mut computer = kept(case);
        let had = computer.heard();
        computer.restarts(at(60.0));
        computer.start(Write::Shows, ALL_STEPS);
        assert!(near(computer.heard()[0], had[0]), "{case:?}");
        let row = computer.row;
        computer.restarts(at(60.0));
        computer.start(Write::Shows, ALL_STEPS);
        computer.restarts(at(80.0));
        computer.start(Write::Shows, ALL_STEPS);
        assert_eq!(computer.row, row, "{case:?}");
        let raised = position_db(80.0) - position_db(60.0);
        assert!(near(computer.heard()[0], had[0] + raised), "{case:?}");
    }
}

// covers: S545
#[test]
fn a_volume_he_took_to_0_is_asked_for_again_at_0() {
    for case in lowered() {
        let mut computer = kept(case);
        computer.moves_to(0.0, false);
        let record = computer.record.expect("confirmed");
        assert_eq!(record.seen, Some(at(0.0)), "{case:?}");
        computer.restarts(at(case.v));
        let next = computer.next_start(&record, computer.volume, STOOD);
        assert_eq!(next, NextStart::AsksAgain, "no row carries a 0: {case:?}");
        assert_eq!(record.wait_gain_db(computer.volume), SILENT, "{case:?}");
    }
    // The power goes twice, with a kill around the second write.
    let zero = cases().find(|case| case.asked == Some(0.0));
    let zero = zero.expect("a case");
    for (write, steps) in ways() {
        for relaunches in 0..3 {
            let mut computer = kept(zero);
            computer.restarts(at(zero.v));
            computer.start(write, steps);
            for _ in 0..relaunches {
                computer.start(Write::Shows, ALL_STEPS);
            }
            computer.restarts(at(zero.v));
            computer.start(Write::Shows, ALL_STEPS);
            let way = format!("{write:?} {steps}, {relaunches}");
            assert_eq!(computer.volume, at(0.0), "{way}");
            assert_eq!(computer.heard(), [SILENT; 2], "{way}");
        }
    }
}

/// How a start may go: what its write does, and after how many steps it ends.
fn ways() -> impl Iterator<Item = (Write, usize)> {
    [Write::Shows, Write::Late, Write::Lost]
        .into_iter()
        .flat_map(|write| (0..=ALL_STEPS).map(move |steps| (write, steps)))
}

// covers: S545
#[test]
fn a_kill_at_any_step_leaves_no_speaker_louder_than_before_the_fold() {
    for case in cases() {
        for first in ways() {
            for second in ways() {
                // After a power cut the computer is back at v.
                for power_cut in [None, Some(0), Some(1)] {
                    let way = format!("{first:?}, {second:?}, {power_cut:?}");
                    let mut computer = Computer::new(case);
                    for (number, (write, steps)) in [first, second].into_iter().enumerate() {
                        computer.start(write, steps);
                        if power_cut == Some(number) {
                            computer.restarts(at(case.v));
                        }
                    }
                    for _ in 0..2 {
                        computer.start(Write::Shows, ALL_STEPS);
                        computer.plays_no_louder_than_before(&way);
                    }
                }
            }
        }
    }
}

/// The arrival of the case at 50, with an old master of 70 and row 100.
fn arrival() -> Arrival {
    let fifty = |case: &Case| case.old_master == 70.0 && case.row == 100.0;
    Computer::new(cases().find(fifty).expect("a case")).arrival()
}

fn record() -> FoldRecord {
    arrival().record(at(35.0), 70.0)
}

/// That record once its fold is kept at 35.
fn confirmed() -> FoldRecord {
    let confirmed = record().confirmed(at(50.0), at(35.0));
    confirmed.expect("a level that can be read")
}

// covers: S545
#[test]
fn what_the_output_reads_decides_at_the_next_start() {
    let sixteen = Step::Position(1.0 / 16.0);
    let percent = Step::Position(0.01);
    let moves = [at(60.0), at(20.0)];
    for (reading, step, next) in [
        (35.0, percent, NextStart::Settles),
        (35.4, percent, NextStart::Settles),
        (37.5, sixteen, NextStart::Settles),
        (10.0, percent, NextStart::Settles),
        (0.0, percent, NextStart::Settles),
        (50.0, percent, NextStart::AsksAgain),
        (60.0, percent, NextStart::AsksAgain),
        (42.0, percent, NextStart::Goes),
        (90.0, percent, NextStart::AsksAgain),
    ] {
        let reads = record().reads(moves, at(reading), STOOD, step);
        assert_eq!(reads, next, "{reading}");
    }
    let unread = Level {
        position: 0.35,
        db: f64::NAN,
    };
    let next = record().reads(moves, unread, STOOD, percent);
    assert_eq!(next, NextStart::Waits);
    // On 16 steps 6.25 lies near an asked 4, but is still v.
    let low = FoldRecord {
        found: at(6.25),
        asked: at(4.0),
        ..record()
    };
    let next = low.reads([], at(6.25), STOOD, sixteen);
    assert_eq!(next, NextStart::AsksAgain);
}

// covers: S545
#[test]
fn only_0_counts_as_the_0_asked_for() {
    let zero = FoldRecord {
        asked: at(0.0),
        gain_db: SILENT,
        ..record()
    };
    let sixteen = Step::Position(1.0 / 16.0);
    for (reading, next) in [
        (0.0, NextStart::Settles),
        (2.0, NextStart::Goes),
        (50.0, NextStart::AsksAgain),
    ] {
        let reads = zero.reads([], at(reading), STOOD, sixteen);
        assert_eq!(reads, next, "{reading}");
    }
    assert_eq!(zero.wait_gain_db(at(50.0)), SILENT);
    // The wait ends with the 0 or with a move, not with the level from before.
    let ends = |read: f64| zero.confirmed(at(50.0), at(read)).is_some();
    assert_eq!([0.0, 2.0, 50.0].map(ends), [true, true, false]);
    let confirmed = zero.confirmed(at(50.0), at(0.0)).expect("the 0 shows");
    for reading in [0.0, 2.0, 50.0] {
        assert_eq!(confirmed.wait_gain_db(at(reading)), SILENT, "{reading}");
    }
}

// covers: S545
#[test]
fn the_boot_decides_what_a_confirmed_record_does() {
    let boots = [Boot::Same, Boot::Later, Boot::Unknown];
    let [keeps, goes, lost] = [NextStart::Keeps, NextStart::Goes, NextStart::Lost];
    let again = NextStart::AsksAgain;
    // What was seen last, what the launch read first, and what it reads now.
    for (seen, first, now, next) in [
        (40.0, 40.0, 40.0, [keeps, goes, keeps]),
        (40.0, 38.0, 38.0, [keeps, keeps, keeps]),
        (40.0, 0.0, 0.0, [keeps, keeps, keeps]),
        (40.0, 41.0, 41.0, [keeps, lost, lost]),
        (40.0, 50.0, 50.0, [lost, lost, lost]),
        (40.0, 90.0, 90.0, [keeps, lost, lost]),
        (40.0, 50.0, 56.0, [lost, lost, lost]),
        (40.0, 50.0, 40.0, [keeps, keeps, keeps]),
        (60.0, 50.0, 50.0, [keeps, keeps, keeps]),
        (0.0, 0.0, 0.0, [keeps, goes, keeps]),
        (0.0, 2.0, 2.0, [keeps, again, again]),
        (0.0, 50.0, 50.0, [again, again, again]),
    ] {
        let record = confirmed().moved(at(seen));
        assert_eq!(record.seen, Some(at(seen)));
        let launch =
            |stood| boots.map(|boot| record.at_launch(at(first), at(now), stood, boot, PERCENT));
        assert_eq!(launch(STOOD), next, "{seen}, {first}, {now}");
        assert_eq!(launch(Duration::ZERO), [NextStart::Waits; 3]);
    }
    assert_eq!(record().moved(at(40.0)), record(), "not confirmed yet");
}

// covers: S545
#[test]
fn levels_a_position_cant_tell_apart_are_compared_in_db() {
    // Windows gives no position for a dB before it is written.
    let level = |db: f64| Level { position: 0.5, db };
    let windows = FoldRecord {
        found: level(-5.33),
        asked: level(-52.76),
        ..record()
    };
    for (db, next) in [
        (-52.5, NextStart::Settles),
        (-53.25, NextStart::Settles),
        (-52.0, NextStart::Goes),
        (-5.33, NextStart::AsksAgain),
    ] {
        let reads = windows.reads([], level(db), STOOD, Step::Db(0.75));
        assert_eq!(reads, next, "{db}");
    }
    let kept = windows.confirmed(windows.found, level(-52.5));
    let kept = kept.expect("a level that can be read");
    for (db, boot, next) in [
        (-52.5, Boot::Later, NextStart::Goes),
        (-52.0, Boot::Later, NextStart::Lost),
        (-5.6, Boot::Same, NextStart::Lost),
        (-8.0, Boot::Same, NextStart::Keeps),
    ] {
        let next_start = kept.at_launch(level(db), level(db), STOOD, boot, Step::Db(0.75));
        assert_eq!(next_start, next, "{db}");
    }
    // Above 100 % on Linux the slider stands still.
    let above = FoldRecord {
        found: Level {
            position: 1.0,
            db: 6.0,
        },
        asked: at(100.0),
        ..record()
    };
    let reads = |level| above.reads([], level, STOOD, Step::Position(0.01));
    assert_eq!(reads(at(100.0)), NextStart::Settles);
    assert_eq!(reads(above.found), NextStart::AsksAgain);
}

// covers: S545
#[test]
fn a_record_counts_only_while_no_other_version_ran() {
    let record = record();
    assert!(record.counts(100.0, 70.0, false));
    assert!(!record.counts(60.0, 70.0, false), "another row");
    assert!(!record.counts(100.0, 30.0, false), "another master");
    assert!(!record.counts(100.0, 70.0, true), "folded without it");
    assert!(confirmed().counts(60.0, 30.0, true));
    assert!(!confirmed().counts(100.0, 70.0, false), "the mark is gone");
}

// covers: S545
#[test]
fn a_level_that_cant_be_read_decides_nothing() {
    let unread = Level {
        position: 0.35,
        db: f64::NAN,
    };
    let confirmed = confirmed();
    let taken = at(35.0).db - at(50.0).db;
    assert!(near(confirmed.wait_gain_db(unread), taken));
    assert_eq!(confirmed.moved(unread), confirmed);
    assert_eq!(record().confirmed(at(50.0), unread), None);
    for boot in [Boot::Same, Boot::Later, Boot::Unknown] {
        let next = confirmed.at_launch(unread, unread, STOOD, boot, PERCENT);
        assert_eq!(next, NextStart::Waits, "{boot:?}");
    }
}

// covers: S545, S502
#[test]
fn what_the_wait_took_off_the_others_stays_off_after_a_kill() {
    let waited = Arrival {
        fell_db: -20.0,
        ..arrival()
    };
    let record = waited.record(at(35.0), 70.0);
    assert!(near(record.gain_db, position_db(70.0) - 20.0));
    let killed = Arrival {
        found: at(35.0),
        ..arrival()
    };
    let settled = |arrival: Arrival| arrival.settle(Some(at(35.0))).expect("settled");
    let next = settled(record.arrival(killed));
    assert!(near(next.offset.k_db, settled(waited).offset.k_db));
    assert_eq!((next.row, next.notice), (Some(100.0), Notice::LowerNumber));
    // A gain he gave the others on another output since then stays.
    for (gain_db, fell_db) in [(position_db(70.0), -20.0), (0.0, 0.0), (-40.0, 0.0)] {
        let last = SavedMaster {
            gain_db,
            ..SavedMaster::default()
        };
        let later = Arrival {
            before: Before::Changed(last),
            ..killed
        };
        assert_eq!(record.arrival(later).fell_db, fell_db, "{gain_db}");
    }
}

/// The outputs' step in the orders below.
const PERCENT: Step = Step::Position(0.01);

/// A moment of an order: the host's next step, the user or the computer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Event {
    Launch,
    /// The host goes on, once the level it reads has stood.
    Next,
    /// The same after the user turned the output down by 20 dB (S502).
    TurnedDown,
    /// The host writes the level its saved record asks for.
    Writes(Write),
    /// 5 s after the write.
    WaitEnds,
    Move(f64),
    Kill,
    /// The power goes. An output AudioSync wrote comes back at its level here.
    PowerCut([f64; 2]),
    /// A [`Write::Late`] shows.
    LateShows,
    /// An audio service restarts with the volume from before AudioSync's write.
    ServiceRestarts,
    /// The other output becomes the default one.
    Switch,
}

/// A write of the host's with its wait, the record already saved.
#[derive(Clone, Copy, Debug)]
struct Asked {
    /// The fold, or none where 0 is asked for again.
    fold: Option<Arrival>,
    written: bool,
}

/// One of the two outputs in a [`World`].
struct Output {
    volume: Level,
    on_its_way: Option<Level>,
    /// What a power cut may bring back, in percent, while it is unsure that the
    /// computer kept the level it reads.
    levels: Vec<f64>,
    unsure: bool,
    /// The level right before AudioSync's last write, and that write's boot.
    written_over: Option<(Level, u32)>,
    row: f64,
    folded: bool,
    fell_db: f64,
    record: Option<FoldRecord>,
    seen_in: Option<u32>,
    /// What this launch read first, while the record waits.
    waits: Option<Level>,
    /// The level it last played at with nothing on its way, and the boot.
    played_at: Option<(Level, u32)>,
    /// The level is one the user chose or has heard.
    his: bool,
    /// He moved the volume while the record waited.
    pressed_early: bool,
    /// Its loudness in dB before the fold, as he last had it, and folded once.
    before: f64,
    had: f64,
    least: f64,
}

/// A computer with two outputs, and a small host that does what
/// `audiosync_core.h` says and nothing else.
struct World {
    old_master: f64,
    outputs: [Output; 2],
    default: usize,
    boot: u32,
    runs: bool,
    /// Master's memory, with the output it belongs to.
    master: Option<(usize, SavedMaster)>,
    asked: Option<Asked>,
    /// The stream has taken the default output over.
    taken_over: bool,
    /// Where the running fold puts the default output, in dB.
    target: f64,
    others_had: f64,
    others_least: f64,
    /// The first raise after an old master of 0 brings the others in.
    first_raise: bool,
}

fn percent(level: Level) -> f64 {
    (level.position * 100.0).round()
}

/// The others' gain on the line of `saved`, with its output at `level`.
fn others_at(saved: SavedMaster, level: Level) -> f64 {
    let master = Master {
        model: MasterModel::SystemVolume,
        level,
        offset: saved.offset,
        muted: false,
        held: false,
    };
    20.0 * master.gains().others.log10()
}

impl World {
    fn new(old_master: f64, volumes: [f64; 2], rows: [f64; 2]) -> World {
        let output = |index: usize| Output {
            volume: at(volumes[index]),
            on_its_way: None,
            levels: vec![volumes[index]],
            unsure: false,
            written_over: None,
            row: rows[index],
            folded: false,
            fell_db: 0.0,
            record: None,
            seen_in: None,
            waits: None,
            played_at: None,
            his: true,
            pressed_early: false,
            before: SILENT,
            had: SILENT,
            least: SILENT,
        };
        let mut world = World {
            old_master,
            outputs: [output(0), output(1)],
            default: 0,
            boot: 1,
            runs: false,
            master: None,
            asked: None,
            taken_over: false,
            target: SILENT,
            others_had: position_db(old_master),
            others_least: position_db(old_master),
            first_raise: false,
        };
        world.meets(0);
        world.meets(1);
        world
    }

    fn now(&self) -> &Output {
        &self.outputs[self.default]
    }

    fn output(&mut self) -> &mut Output {
        &mut self.outputs[self.default]
    }

    fn memory(&self) -> Option<SavedMaster> {
        self.master.map(|(_, saved)| saved)
    }

    /// The others' gain as it is saved.
    fn gain_db(&self) -> f64 {
        let old = position_db(self.old_master);
        self.memory().map_or(old, |saved| saved.gain_db.min(0.0))
    }

    /// Until its first fold an output plays as the version before had it.
    fn meets(&mut self, index: usize) {
        let gain = self.gain_db();
        let output = &mut self.outputs[index];
        if !output.folded && output.record.is_none() {
            let plays = output.volume.db + gain + position_db(output.row);
            output.before = plays;
            output.had = plays;
            output.least = plays;
        }
    }

    /// The gain he gave the others on another output counts here too (S506).
    fn brings_the_others_gain(&mut self) {
        let gain = self.gain_db();
        let known = self.master.is_some();
        let output = self.output();
        let record = output.record.filter(|record| record.seen.is_none());
        if let (Some(record), true) = (record, known) {
            let plays = record.found.db + gain + position_db(output.row);
            output.had = output.had.max(plays);
        }
    }

    fn arrival(&self, fell_db: f64) -> Arrival {
        let now = self.now();
        let old_master = Before::Update {
            master: self.old_master,
        };
        let before = match self.master {
            None => old_master,
            Some((of, saved)) if of == self.default => Before::Same(saved),
            Some((_, saved)) => Before::Changed(saved),
        };
        Arrival {
            before,
            found: now.volume,
            muted: false,
            lowest_db: position_db(1.0),
            folded: now.folded,
            row: Some(now.row),
            fell_db,
        }
    }

    /// Nothing of the host's is on its way.
    fn is_settled(&self) -> bool {
        self.runs && self.taken_over && self.asked.is_none() && self.now().waits.is_none()
    }

    /// The default output's loudness and the others' gain.
    fn heard(&self) -> [f64; 2] {
        let now = self.now();
        let plays = now.volume.db + position_db(now.row);
        let silent = self.memory().is_some_and(|saved| saved.silent);
        let here = self.master.is_some_and(|(of, _)| of == self.default);
        let others = match (self.memory(), now.record) {
            _ if silent => SILENT,
            (Some(saved), _) if self.is_settled() => others_at(saved, now.volume),
            (
                Some(saved),
                Some(FoldRecord {
                    seen: Some(seen), ..
                }),
            ) if here => others_at(saved, seen),
            (None, Some(record)) => record.gain_db,
            _ => self.gain_db(),
        };
        let waits = now.waits.is_some() || self.asked.is_some();
        let gain = match now.record.filter(|_| waits) {
            _ if self.is_settled() => 0.0,
            Some(record) => record.wait_gain_db(now.volume),
            None if now.folded => 0.0,
            None => self.gain_db(),
        };
        [plays + gain, others]
    }

    /// What the output plays at with its fold kept at `level`.
    fn kept_at(&self, level: Level) -> f64 {
        if level.position == 0.0 || self.target >= level.db {
            return level.db;
        }
        let row = (master_for_gain(self.target - level.db) + 1e-6).floor();
        level.db + position_db(row.max(1.0))
    }

    /// The output reads another level, whoever set it.
    fn shifts(&mut self, index: usize, level: Level) {
        let was = self.outputs[index].volume;
        if level == was {
            return;
        }
        let output = &mut self.outputs[index];
        output.volume = level;
        output.his &= level.db <= was.db;
        output.levels.push(percent(level));
        let of = self.master.map_or(self.default, |(of, _)| of);
        let counts = index == of || index == self.default;
        let own = self.memory().filter(|_| index == of);
        // A level changed while AudioSync is closed ends a silence (S506).
        if let Some(saved) = own.filter(|saved| saved.silent && !self.runs) {
            self.others_had = self.others_had.max(others_at(saved, level));
        }
        if let Some(saved) = self.memory().filter(|_| counts && was.position == 0.0) {
            self.others_least = self.others_least.min(others_at(saved, level));
        }
        if level.db >= was.db {
            return;
        }
        let fell_db = level.db - was.db;
        self.outputs[index].least += fell_db;
        if counts && level.position == 0.0 {
            self.others_least = SILENT;
        } else if let Some(saved) = own {
            let [from, to] = [was, level].map(|level| others_at(saved, level));
            self.others_least = (self.others_least + fell_db.min(to - from)).min(to);
        } else if index == of {
            self.others_least += fell_db;
        }
    }

    /// The host saves the level it reads as the last one seen, with this boot.
    fn sees(&mut self, index: usize) {
        let boot = self.boot;
        let output = &mut self.outputs[index];
        if let Some(record) = output.record.filter(|record| record.seen.is_some()) {
            output.record = Some(record.moved(output.volume));
            output.seen_in = Some(boot);
            output.played_at = Some((output.volume, boot));
        }
    }

    /// The level read is the master, as without a record (S506).
    fn follows(&mut self) {
        let settled = self.arrival(0.0).settle(None);
        let settled = settled.expect("a readable level");
        self.master = Some((self.default, settled.saved));
        self.taken_over = true;
        self.sees(self.default);
    }

    /// The one save that keeps a fold, or a 0 asked for again.
    fn keeps(&mut self, fold: Arrival, record: Option<FoldRecord>) {
        let volume = self.now().volume;
        let settled = fold.settle(Some(volume)).expect("a readable level");
        let (plays, target) = (self.kept_at(volume), self.target);
        let boot = self.boot;
        let output = self.output();
        if !output.folded && fold.found.position > 0.0 {
            output.least = output.least.min(plays);
            if target > SILENT {
                output.before = output.before.max(plays);
            }
        }
        output.row = settled.row.unwrap_or(output.row);
        output.folded = true;
        output.record = record;
        output.seen_in = Some(boot);
        self.master = Some((self.default, settled.saved));
        self.taken_over = true;
        self.asked = None;
    }

    fn launches(&mut self) {
        self.runs = true;
        let (boot, old_master) = (self.boot, self.old_master);
        for output in &mut self.outputs {
            let last = match output.record.and_then(|record| record.seen) {
                Some(seen) => output.seen_in.map(|seen_in| (seen, seen_in)),
                None => output.played_at,
            };
            if last.is_some_and(|(level, seen_in)| level == output.volume && seen_in != boot) {
                output.unsure = false;
                output.levels = vec![percent(output.volume)];
            }
            let (row, folded) = (output.row, output.folded);
            let record = output.record;
            output.record = record.filter(|record| record.counts(row, old_master, folded));
            output.waits = output.record.map(|_| output.volume);
        }
        self.meets(self.default);
        self.brings_the_others_gain();
    }

    fn closes(&mut self) {
        let memory = self.memory();
        for output in &mut self.outputs {
            if output.waits.take().is_some() && output.pressed_early {
                // The next launch finds that move as one made while closed.
                let plays = output.volume.db + position_db(output.row);
                output.had = output.had.max(plays);
                let others = memory.map_or(SILENT, |saved| others_at(saved, output.volume));
                self.others_had = self.others_had.max(others);
            }
            output.pressed_early = false;
        }
        self.runs = false;
        self.asked = None;
        self.taken_over = false;
    }

    /// What a launch does with a confirmed record; whether there was one.
    fn decides_at_launch(&mut self) -> bool {
        for index in 0..2 {
            let output = &self.outputs[index];
            let waiting = output.record.filter(|record| record.seen.is_some());
            let (Some(record), Some(first)) = (waiting, output.waits) else {
                continue;
            };
            let boot = match output.seen_in {
                None => Boot::Unknown,
                Some(boot) if boot == self.boot => Boot::Same,
                Some(_) => Boot::Later,
            };
            let (now, row) = (output.volume, output.row);
            let next = record.at_launch(first, now, STOOD, boot, PERCENT);
            if next == NextStart::AsksAgain && index != self.default {
                continue;
            }
            self.outputs[index].waits = None;
            match next {
                NextStart::AsksAgain => {
                    let record = FoldRecord {
                        found: now,
                        ..record
                    };
                    self.outputs[index].record = Some(record);
                    self.outputs[index].seen_in = None;
                    self.asked = Some(Asked {
                        fold: None,
                        written: false,
                    });
                    return true;
                }
                NextStart::Lost => {
                    self.outputs[index].row = record.lost_row(row, now);
                    if let Some((_, saved)) = self.master.filter(|(of, _)| *of == index) {
                        self.master = Some((index, record.lost_master(saved, now)));
                    }
                    self.sees(index);
                }
                NextStart::Keeps => self.sees(index),
                NextStart::Goes => self.outputs[index].record = None,
                NextStart::Waits | NextStart::Settles => panic!("{next:?} for {record:?}"),
            }
            self.outputs[index].his = true;
            return true;
        }
        false
    }

    /// The host's next step, the output turned down by `fell_db` before it.
    fn goes_on(&mut self, fell_db: f64) {
        if self.decides_at_launch() {
            return;
        }
        let now = self.now();
        if let (Some(record), Some(_)) = (now.record, now.waits) {
            self.output().waits = None;
            self.decides_as_the_stream_starts(record);
        } else if self.asked.is_some_and(|asked| !asked.written) {
            self.writes(Write::Shows);
        } else if self.asked.is_some() {
            self.reads_after_the_write(false);
        } else if !self.taken_over {
            self.takes_over(fell_db);
        }
    }

    fn decides_as_the_stream_starts(&mut self, record: FoldRecord) {
        let volume = self.now().volume;
        let next = record.reads([], volume, STOOD, PERCENT);
        if next == NextStart::Goes {
            self.output().record = None;
            return;
        }
        // What he chose for the others since then wins over the turn-down.
        let fell_db = self.now().fell_db;
        if near(self.gain_db() + fell_db, record.gain_db) {
            self.others_least += fell_db;
        }
        self.target = record.found.db + self.gain_db() + position_db(record.row);
        for level in [record.asked, record.found, volume] {
            let plays = self.kept_at(level);
            let output = self.output();
            output.least = output.least.min(plays);
        }
        let fold = record.arrival(self.arrival(0.0));
        match next {
            NextStart::Settles => self.keeps(fold, record.confirmed(record.found, volume)),
            NextStart::AsksAgain => {
                self.asked = Some(Asked {
                    fold: Some(fold),
                    written: false,
                });
            }
            _ => panic!("{next:?} for {record:?}"),
        }
    }

    /// The stream takes the default output over with no record to go by.
    fn takes_over(&mut self, fell_db: f64) {
        if self.now().folded {
            self.follows();
            return;
        }
        let fold = self.arrival(fell_db);
        let volume = fold.found;
        self.target = volume.db + self.gain_db() + position_db(self.now().row);
        self.others_least += fell_db;
        let target = self.target;
        let output = self.output();
        output.fell_db = fell_db;
        output.before = output.before.max(target);
        let asked = match fold.lower() {
            None => {
                // What a power cut brings back then is the user's own (S506).
                output.unsure = false;
                output.levels = vec![percent(volume)];
                self.keeps(fold, None);
                return;
            }
            Some(Lower::Zero) => at(0.0),
            Some(Lower::To(db)) => at((slider_at_or_below(db, volume.position) * 100.0).round()),
        };
        let [low, high] = [asked, volume].map(|level| self.kept_at(level));
        let record = fold.record(asked, self.old_master);
        let output = self.output();
        output.least = low.min(high);
        output.before = output.before.max(low).max(high);
        output.record = Some(record);
        output.seen_in = None;
        self.asked = Some(Asked {
            fold: Some(fold),
            written: false,
        });
    }

    fn writes(&mut self, write: Write) {
        let (boot, index) = (self.boot, self.default);
        let Some(asked) = self.asked.filter(|asked| !asked.written) else {
            return;
        };
        self.asked = Some(Asked {
            written: true,
            ..asked
        });
        let output = self.output();
        let record = output.record.expect("saved before the write");
        let level = asked.fold.map_or(at(0.0), |_| record.asked);
        output.unsure = true;
        output.written_over = Some((output.volume, boot));
        match write {
            Write::Shows => self.shifts(index, level),
            Write::Late => output.on_its_way = Some(level),
            Write::Lost => {}
        }
    }

    /// The wait for a write, `over` after its 5 s.
    fn reads_after_the_write(&mut self, over: bool) {
        let Some(asked) = self.asked.filter(|asked| asked.written) else {
            return;
        };
        let output = self.now();
        let volume = output.volume;
        let (was, _) = output.written_over.expect("a write");
        let record = output.record.expect("saved before the write");
        if volume == was && !over {
            return;
        }
        let Some(record) = record.confirmed(was, volume) else {
            return;
        };
        let fold = asked.fold.unwrap_or_else(|| self.arrival(0.0));
        self.keeps(fold, Some(record));
    }

    fn moves(&mut self, percent: f64) {
        let (index, level, asked) = (self.default, at(percent), self.asked);
        if level == self.now().volume || asked.is_some_and(|asked| !asked.written) {
            return;
        }
        let gain = self.gain_db();
        self.first_raise |= gain == SILENT;
        let settled = self.is_settled();
        let his = self.now().his || !self.runs;
        self.shifts(index, level);
        // Of several moves on their way only the last is known.
        self.output().on_its_way = None;
        self.output().his = his;
        if settled {
            self.follows();
            let [plays, others] = self.heard();
            self.output().had = plays;
            self.output().least = plays;
            self.others_had = others;
            self.others_least = others;
            return;
        }
        let line = self
            .memory()
            .map_or(SILENT, |saved| others_at(saved, level));
        let of_it = self.master.is_some_and(|(of, _)| of == index);
        let (runs, output) = (self.runs, self.output());
        let waits = output.waits.is_some();
        let own = if output.folded { 0.0 } else { gain };
        let plays = level.db + position_db(output.row) + own;
        let counts = if asked.is_some() {
            let raised = if gain == SILENT { level.db } else { plays };
            output.had = output.had.max(raised);
            asked.is_some_and(|asked| asked.fold.is_none())
        } else if runs && waits {
            // From a level that came back his key press is no choice of its own.
            output.pressed_early = true;
            let chose = his && output.folded;
            if chose {
                output.had = output.had.max(plays);
            }
            chose
        } else {
            output.had = output.had.max(plays);
            of_it
        };
        if counts {
            self.others_had = self.others_had.max(line);
        }
        if runs && asked.is_none() && !waits {
            self.sees(index);
        }
    }

    fn power_goes(&mut self, back: [f64; 2]) {
        self.closes();
        self.boot += 1;
        for (index, back) in back.into_iter().enumerate() {
            self.outputs[index].on_its_way = None;
            if !self.outputs[index].unsure {
                continue;
            }
            self.shifts(index, at(back));
            let output = &mut self.outputs[index];
            let seen = output.record.and_then(|record| record.seen);
            let last = seen.or(output.played_at.map(|(level, _)| level));
            if last == Some(output.volume) {
                output.unsure = false;
                output.levels = vec![percent(output.volume)];
            }
        }
    }

    fn late_writes_show(&mut self) {
        for index in 0..2 {
            let output = &mut self.outputs[index];
            let his = output.his;
            let Some(level) = output.on_its_way.take() else {
                continue;
            };
            self.shifts(index, level);
            self.outputs[index].his = his;
            let own = self.master.filter(|(of, _)| *of == index && self.runs);
            let silent = own.filter(|(_, saved)| saved.silent && level.position > 0.0);
            if let Some((_, saved)) = silent {
                // A write of AudioSync's own ends no silence, only a move does.
                let saved = SavedMaster {
                    position: level.position,
                    db: Some(level.db),
                    ..saved
                };
                self.master = Some((index, saved));
            }
            if index == self.default && self.is_settled() {
                self.follows();
                let [plays, others] = self.heard();
                self.output().least = plays;
                self.others_least = others;
            }
        }
    }

    fn service_restarts(&mut self) {
        let now = self.now();
        let found = now.record.map(|record| record.found);
        let Some((level, boot)) = now.written_over else {
            return;
        };
        if now.unsure && !self.runs && boot == self.boot && found == Some(level) {
            self.shifts(self.default, level);
        }
    }

    fn switches(&mut self) {
        if self.gain_db() == SILENT {
            // Another default output with no gain known brings its own sound.
            return;
        }
        let asks = self.asked.take().is_some();
        self.taken_over = false;
        if self.runs {
            let output = self.output();
            let open = output.record.filter(|record| asks || record.seen.is_none());
            if open.is_some() {
                output.waits = Some(output.volume);
            }
        }
        self.default = 1 - self.default;
        self.meets(self.default);
        self.brings_the_others_gain();
    }

    /// `event`, and whether every speaker then plays as the clause allows.
    fn plays(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::Launch => self.launches(),
            Event::Next => self.goes_on(0.0),
            Event::TurnedDown => self.goes_on(-20.0),
            Event::Writes(write) => self.writes(write),
            Event::WaitEnds => self.reads_after_the_write(true),
            Event::Move(percent) => self.moves(percent),
            Event::Kill => self.closes(),
            Event::PowerCut(back) => self.power_goes(back),
            Event::LateShows => self.late_writes_show(),
            Event::ServiceRestarts => self.service_restarts(),
            Event::Switch => self.switches(),
        }
        if !self.runs {
            return Ok(());
        }
        let [plays, others] = self.heard();
        let now = self.now();
        let most = now.before.max(now.had);
        if plays > most + SLACK {
            return Err(format!("the output at {plays:.2}, over {most:.2}"));
        }
        let old = position_db(self.old_master);
        let mut most = self.others_had.max(old);
        if self.first_raise {
            most = most.max(now.volume.db);
        }
        if others > most + SLACK {
            return Err(format!("the others at {others:.2}, over {most:.2}"));
        }
        if !self.is_settled() {
            return Ok(());
        }
        let least = now.least;
        if plays < least - SLACK {
            return Err(format!("folded twice, at {plays:.2}, under {least:.2}"));
        }
        let least = self.others_least;
        let silent = self.memory().is_some_and(|saved| saved.silent);
        if others < least - SLACK && !silent {
            return Err(format!(
                "the others twice, at {others:.2}, under {least:.2}"
            ));
        }
        self.others_had = others;
        if others > SILENT {
            self.others_least = others;
            self.first_raise = false;
        }
        let boot = self.boot;
        let output = self.output();
        output.had = plays;
        output.least = plays;
        output.played_at = Some((output.volume, boot));
        output.his = true;
        Ok(())
    }
}

/// The old master, and each output's volume and row.
type Start = (f64, [f64; 2], [f64; 2]);

/// The world after `order`, or where it came out wrong.
fn played((old_master, volumes, rows): Start, order: &[Event]) -> Result<World, String> {
    let mut world = World::new(old_master, volumes, rows);
    for (number, event) in order.iter().enumerate() {
        let wrong = |why| format!("{why}, at {event:?}, number {}", number + 1);
        world.plays(*event).map_err(wrong)?;
    }
    Ok(world)
}

/// A launch up to the last save of a fold whose write shows.
const FOLDS: [Event; 4] = [
    Event::Launch,
    Event::Next,
    Event::Writes(Write::Shows),
    Event::Next,
];

/// The others raised with one output, and the fold of the other one after that.
const RAISED_THERE: [Event; 5] = [
    Event::Move(100.0),
    Event::Switch,
    Event::Next,
    Event::Writes(Write::Shows),
    Event::Next,
];

/// The computer back at 50 after a power cut, and AudioSync's launch there.
const V_IS_BACK: [Event; 2] = [Event::PowerCut([50.0; 2]), Event::Launch];

// covers: S545, S506
#[test]
fn the_orders_found_before_play_no_speaker_louder_and_fold_none_twice() {
    use Event::*;
    let (full, quarter) = ([100.0; 2], [25.0, 100.0]);
    let folded = |then: &[Event]| [&FOLDS[..], then].concat();
    let back = V_IS_BACK[0];
    let orders = [
        (
            "a 0 that shows after the wait, then v back",
            (0.0, [50.0; 2], quarter),
            [
                &[Launch, Next, Writes(Write::Late), WaitEnds, LateShows][..],
                &V_IS_BACK,
                &[Next],
            ]
            .concat(),
        ),
        (
            "no lower volume showed, then the level from before his last move",
            (8.0, [50.0; 2], quarter),
            [
                &[Move(2.0), Launch, Next, Writes(Write::Late), WaitEnds][..],
                &V_IS_BACK,
                &[Next, Next],
            ]
            .concat(),
        ),
        (
            "he raised it, v came back, he lowered it, v came back",
            (5.0, [50.0; 2], full),
            folded(&[
                Move(60.0),
                back,
                Launch,
                Next,
                Next,
                Move(2.0),
                back,
                Launch,
                Next,
                Next,
            ]),
        ),
        (
            "a volume key right after a launch that finds v back",
            (5.0, [50.0; 2], full),
            folded(&[back, Launch, Move(56.0), Next, Next]),
        ),
        (
            "the same key where an audio service brought v back",
            (70.0, [50.0; 2], full),
            folded(&[Kill, ServiceRestarts, Launch, Move(90.0), Next, Next]),
        ),
        (
            "0 asked for again and never shown",
            (0.0, [50.0; 2], quarter),
            folded(&[back, Launch, Next, Writes(Write::Lost), Next, WaitEnds]),
        ),
        (
            "not kept yet, and back above v",
            (70.0, [90.0, 50.0], full),
            [
                &[Move(50.0), Launch, Next, Writes(Write::Lost)][..],
                &[PowerCut([90.0, 50.0]), Launch, Next],
                &[Writes(Write::Shows), Next],
            ]
            .concat(),
        ),
        (
            "killed, then the others raised on another output",
            (5.0, [50.0; 2], full),
            [&[Launch, Next, Kill, Switch][..], &FOLDS, &RAISED_THERE].concat(),
        ),
        (
            "the same after he turned the first output down",
            (5.0, [50.0; 2], full),
            [
                &[Launch, TurnedDown, Kill, Switch][..],
                &FOLDS,
                &RAISED_THERE,
            ]
            .concat(),
        ),
        (
            "v back in the same boot",
            (70.0, [50.0; 2], full),
            folded(&[Kill, ServiceRestarts, Launch, Next, Next]),
        ),
        (
            "v back, then a level from before v",
            (5.0, [100.0, 50.0], full),
            [
                &[Move(50.0)][..],
                &FOLDS,
                &[back, Launch, Next, Next],
                &[PowerCut([100.0, 50.0]), Launch, Next, Next],
            ]
            .concat(),
        ),
        (
            "v back while another output is the default one",
            (70.0, [50.0; 2], full),
            folded(&[Move(2.0), Switch, back, Launch, Next, Switch, Next]),
        ),
    ];
    let wrong: Vec<String> = orders
        .into_iter()
        .filter_map(|(name, start, order)| {
            let why = played(start, &order).err()?;
            Some(format!("{name}: {why}"))
        })
        .collect();
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

// covers: S545
#[test]
fn a_raise_ends_the_asking_for_0() {
    use Event::*;
    let raised = [Next, Writes(Write::Lost), Move(35.0), Next, Kill, Launch];
    let order = [&FOLDS[..], &V_IS_BACK, &raised, &[Next, Next]].concat();
    let world = played((0.0, [50.0; 2], [25.0, 100.0]), &order);
    let world = world.expect("no speaker louder");
    assert!(world.is_settled(), "asked once more");
    assert_eq!(world.now().volume, at(35.0));
}

// covers: S545
#[test]
fn a_0_asked_for_again_takes_nothing_off_the_others_gain() {
    use Event::*;
    let again = [Next, Writes(Write::Shows), Next];
    let order = [&FOLDS[..], &[Move(0.0)], &V_IS_BACK, &again].concat();
    let world = played((5.0, [50.0; 2], [100.0; 2]), &order);
    let gain = world.expect("no speaker louder").gain_db();
    assert!(near(gain, position_db(5.0)), "{gain}");
}

/// xorshift64 with a fixed start, so every run plays the same orders.
struct Random(u64);

impl Random {
    fn below(&mut self, count: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % count
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn event(&mut self, world: &World) -> Event {
        let writes = world.asked.is_some_and(|asked| !asked.written);
        match self.below(19) {
            0 if world.runs => Event::Kill,
            1 => {
                let [a, b] = &world.outputs;
                Event::PowerCut([self.pick(&a.levels), self.pick(&b.levels)])
            }
            2 | 3 => Event::Move(self.pick(&MOVES)),
            4 => Event::LateShows,
            5 => Event::ServiceRestarts,
            6 => Event::Switch,
            _ if !world.runs => Event::Launch,
            _ if writes => Event::Writes(self.pick(&[Write::Shows, Write::Late, Write::Lost])),
            7..=10 if world.asked.is_some() => Event::WaitEnds,
            7..=10 => Event::TurnedDown,
            _ => Event::Next,
        }
    }
}

/// Where the user moves the volume in a random order.
const MOVES: [f64; 9] = [0.0, 2.0, 10.0, 35.0, 45.0, 56.0, 60.0, 90.0, 100.0];

const ORDERS: usize = 100_000;

// covers: S545, S502, S506
#[test]
fn no_random_order_of_kills_power_cuts_and_moves_plays_louder_or_folds_twice() {
    let mut random = Random(0x5545_2026_1225);
    let mut wrong = Vec::new();
    for _ in 0..ORDERS {
        let start: Start = (
            random.pick(&[0.0, 5.0, 8.0, 70.0, 100.0]),
            [(); 2].map(|()| random.pick(&[5.0, 50.0, 100.0])),
            [(); 2].map(|()| random.pick(&[25.0, 100.0])),
        );
        let mut world = World::new(start.0, start.1, start.2);
        let mut order = Vec::new();
        for _ in 0..40 {
            let event = random.event(&world);
            order.push(event);
            if let Err(why) = world.plays(event) {
                wrong.push((order.len(), format!("{why}: {start:?} {order:?}")));
                break;
            }
        }
    }
    wrong.sort();
    let shortest: Vec<String> = wrong.iter().take(8).map(|(_, why)| why.clone()).collect();
    assert!(
        wrong.is_empty(),
        "{} of {ORDERS} orders, the shortest:\n{}",
        wrong.len(),
        shortest.join("\n")
    );
}
