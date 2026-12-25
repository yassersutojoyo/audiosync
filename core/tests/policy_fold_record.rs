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
#[derive(Clone, Copy, Debug)]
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
            (
                record.reads([], self.volume, STOOD, self.step()),
                record,
                record.arrival(arrival),
            )
        });
        let (arrival, record) = match next {
            Some((NextStart::AsksAgain, record, arrival)) => (arrival, record),
            Some((NextStart::Settles, record, arrival)) => {
                if steps == ALL_STEPS {
                    self.keep(arrival, Some(record));
                }
                return;
            }
            Some((NextStart::Lost, record, _)) => {
                if steps == ALL_STEPS {
                    self.row = record.lost_row(self.row, self.volume);
                    let saved = self.master.expect("confirmed with the mark");
                    self.master = Some(record.lost_master(saved, self.volume));
                    self.record = None;
                }
                return;
            }
            Some((NextStart::Waits, ..)) => panic!("{self:?}"),
            Some((NextStart::Goes, ..)) | None => {
                let Some(lower) = arrival.lower() else {
                    if steps == ALL_STEPS {
                        self.record = None;
                        if !folded {
                            self.keep(arrival, None);
                        }
                    }
                    return;
                };
                let asked = self.asks_for(lower);
                (arrival, arrival.record(asked, self.case.old_master))
            }
        };
        if steps >= 1 {
            self.record = Some(record);
        }
        if steps >= 2 {
            let shown = at(self.case.reads);
            match write {
                Write::Shows => self.volume = shown,
                Write::Late => self.on_its_way = Some(shown),
                Write::Lost => {}
            }
        }
        if steps == ALL_STEPS && !folded {
            self.keep(arrival, Some(record));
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
        self.record = record.and_then(|record| record.confirmed(self.volume));
    }

    /// Until the level has stood, the output may read the one from before the
    /// write or the one after it.
    fn plays_no_louder_until_read(&self, record: &FoldRecord) {
        for level in [at(self.case.v), at(self.case.reads)] {
            let next = record.reads([], level, Duration::ZERO, self.step());
            assert_eq!(next, NextStart::Waits, "{self:?}");
            let plays = level.db + position_db(self.row) + record.wait_gain_db();
            assert!(plays <= self.case.before + SLACK, "{plays}: {self:?}");
        }
        assert!(near(record.gain_db, position_db(self.case.old_master)));
    }

    /// The default output's loudness and the others' gain at a start.
    fn heard(&self) -> [f64; 2] {
        let settled = self.arrival().settle(None).expect("a kept fold");
        let master = Master {
            model: MasterModel::SystemVolume,
            level: self.volume,
            offset: settled.offset,
            muted: false,
            held: settled.held,
        };
        let others = 20.0 * master.gains().others.log10();
        [self.volume.db + position_db(self.row), others]
    }

    fn plays_no_louder_than_before(&self, way: &str) {
        let [output, others] = self.heard();
        let old = position_db(self.case.old_master);
        assert!(others <= old + SLACK, "others {others}, {way}: {self:?}");
        let up = self.volume == at(self.case.v);
        // An output that never shows the 0 of an old master of 0 is S546's.
        if self.case.old_master == 0.0 && up {
            return;
        }
        // The row carries a fold no volume showed, no lower than its target.
        let most = if up {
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
        let kept = computer;
        computer.start(Write::Shows, ALL_STEPS);
        assert!(computer.record.is_none(), "{case:?}");
        assert_eq!(computer.volume, kept.volume, "{case:?}");
        assert_eq!(computer.row, kept.row, "{case:?}");
        assert_eq!(computer.heard(), kept.heard(), "{case:?}");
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
                // After a power cut the computer may be back at v, as long as a
                // start hasn't read the lower volume and dropped the record.
                for power_cut in [None, Some(0), Some(1)] {
                    let way = format!("{first:?}, {second:?}, {power_cut:?}");
                    let mut computer = Computer::new(case);
                    for (number, (write, steps)) in [first, second].into_iter().enumerate() {
                        computer.start(write, steps);
                        if power_cut == Some(number) && computer.record.is_some() {
                            computer.volume = at(case.v);
                            computer.on_its_way = None;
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

// covers: S545
#[test]
fn a_power_cut_after_the_fold_moves_it_onto_the_rows() {
    for case in cases().filter(|case| case.asked.is_some_and(|asked| asked > 0.0)) {
        let mut computer = Computer::new(case);
        computer.start(Write::Shows, ALL_STEPS);
        computer.volume = at(case.v);
        computer.start(Write::Shows, ALL_STEPS);
        assert_eq!(computer.volume, at(case.v), "nothing is written: {case:?}");
        assert!(computer.record.is_none(), "{case:?}");
        let [output, others] = computer.heard();
        assert!(near(output, case.after), "{output}: {case:?}");
        assert!(near(others, position_db(case.old_master)), "{case:?}");
    }
    // A preset's row goes the same way, and a silent one stays silent.
    let confirmed = record().confirmed(at(35.0)).expect("lower");
    assert!(near(confirmed.lost_row(50.0, at(50.0)), 35.0));
    assert_eq!(confirmed.lost_row(0.0, at(50.0)), 0.0);
}

/// The arrival of the case at 50, with an old master of 70 and row 100.
fn arrival() -> Arrival {
    let fifty = |case: &Case| case.old_master == 70.0 && case.row == 100.0;
    Computer::new(cases().find(fifty).expect("a case")).arrival()
}

fn record() -> FoldRecord {
    arrival().record(at(35.0), 70.0)
}

// covers: S545
#[test]
fn what_the_output_reads_decides_at_the_next_start() {
    let sixteen = Step::Position(1.0 / 16.0);
    let percent = Step::Position(0.01);
    let moves = [at(60.0), at(20.0)];
    let confirmed = record().confirmed(at(35.0)).expect("lower");
    for (reading, step, next, once_confirmed) in [
        (35.0, percent, NextStart::Settles, NextStart::Goes),
        (35.4, percent, NextStart::Settles, NextStart::Goes),
        (37.5, sixteen, NextStart::Settles, NextStart::Goes),
        (10.0, percent, NextStart::Settles, NextStart::Goes),
        (0.0, percent, NextStart::Settles, NextStart::Goes),
        (50.0, percent, NextStart::AsksAgain, NextStart::Lost),
        (60.0, percent, NextStart::AsksAgain, NextStart::Lost),
        (42.0, percent, NextStart::Goes, NextStart::Goes),
        (90.0, percent, NextStart::Goes, NextStart::Goes),
    ] {
        let reads = |record: FoldRecord| record.reads(moves, at(reading), STOOD, step);
        assert_eq!(reads(record()), next, "{reading}");
        assert_eq!(reads(confirmed), once_confirmed, "{reading}, confirmed");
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
    let confirmed = zero.confirmed(at(0.0)).expect("lower");
    let sixteen = Step::Position(1.0 / 16.0);
    for (reading, next) in [
        (0.0, NextStart::Settles),
        (2.0, NextStart::Goes),
        (50.0, NextStart::AsksAgain),
    ] {
        let reads = zero.reads([], at(reading), STOOD, sixteen);
        assert_eq!(reads, next, "{reading}");
    }
    let back = confirmed.reads([], at(50.0), STOOD, sixteen);
    assert_eq!(back, NextStart::AsksAgain, "no row carries a volume of 0");
    assert_eq!(zero.wait_gain_db(), SILENT);
    assert_eq!(confirmed.wait_gain_db(), SILENT);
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
    let confirmed = record.confirmed(at(35.0)).expect("lower");
    assert!(confirmed.counts(60.0, 30.0, true));
    assert!(!confirmed.counts(100.0, 70.0, false), "the mark is gone");
    assert_eq!(record.confirmed(at(50.0)), None, "no lower volume showed");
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
}
