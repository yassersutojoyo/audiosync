//! A fold kept whole or not at all (S545): what an output's reading says of
//! its note, and what the rows and the others' gain become.

use std::time::Duration;

use audiosync_core::policy::system_volume::*;

const STEP: Step = Step::Position(0.01);

/// The slider at `percent`, in Linux' dB.
fn at(percent: f64) -> Level {
    Level {
        position: percent / 100.0,
        db: position_db(percent),
    }
}

fn note(last: f64, seen: bool) -> FoldNote {
    FoldNote {
        found: at(50.0),
        last: at(last),
        seen,
    }
}

const HERE: Since = Since {
    same_boot: Some(true),
    orderly: true,
    away: false,
    can_go_away: false,
};

const RESTARTED: Since = Since {
    same_boot: Some(false),
    ..HERE
};

const UNKNOWN: Since = Since {
    same_boot: None,
    ..HERE
};

const HEADPHONES: Since = Since {
    can_go_away: true,
    ..HERE
};

const BACK: Since = Since {
    away: true,
    ..HEADPHONES
};

/// A Mac whose log lacks a shutdown.
const NOT_ORDERLY: Since = Since {
    orderly: false,
    ..RESTARTED
};

// covers: S545
#[test]
fn a_volume_is_lost_in_the_clauses_cases_and_in_no_other() {
    // Found at 50, asked for 35, killed before that was seen.
    let unseen = note(35.0, false);
    for since in [HERE, RESTARTED, UNKNOWN, HEADPHONES, BACK, NOT_ORDERLY] {
        for read in [38.0, 45.0, 50.0, 80.0] {
            assert_eq!(unseen.reads(at(read), since, STEP), Noted::Lost, "{read}");
        }
        assert_eq!(unseen.reads(at(20.0), since, STEP), Noted::Stays);
        assert_eq!(unseen.reads(at(0.0), since, STEP), Noted::Stays);
    }

    let seen = note(35.0, true);
    for since in [RESTARTED, UNKNOWN, HEADPHONES, BACK, NOT_ORDERLY] {
        assert_eq!(seen.reads(at(50.0), since, STEP), Noted::Lost, "{since:?}");
        assert_eq!(seen.reads(at(50.4), since, STEP), Noted::Lost, "{since:?}");
    }
    // Every other raise is the user's.
    assert_eq!(seen.reads(at(50.0), HERE, STEP), Noted::Stays);
    for since in [HERE, RESTARTED, UNKNOWN, HEADPHONES, BACK] {
        for read in [36.0, 45.0, 51.0, 80.0] {
            assert_eq!(seen.reads(at(read), since, STEP), Noted::Stays, "{read}");
        }
    }
    // macOS can bring back a third volume, under the one found or over it.
    for read in [36.0, 45.0, 51.0, 80.0] {
        assert_eq!(seen.reads(at(read), NOT_ORDERLY, STEP), Noted::Lost);
    }
    let same_boot = Since {
        orderly: false,
        ..HERE
    };
    assert_eq!(seen.reads(at(50.0), same_boot, STEP), Noted::Stays);
}

// covers: S545
#[test]
fn a_note_goes_once_a_later_boot_kept_its_volume() {
    for note in [note(35.0, true), note(35.0, false), note(0.0, true)] {
        assert_eq!(note.reads(note.last, HERE, STEP), Noted::Stays);
        assert_eq!(note.reads(note.last, BACK, STEP), Noted::Stays);
        assert_eq!(note.reads(note.last, UNKNOWN, STEP), Noted::Stays);
        assert_eq!(note.reads(note.last, RESTARTED, STEP), Noted::Goes);
        assert_eq!(note.reads(note.last, NOT_ORDERLY, STEP), Noted::Goes);
    }
    // One he raised to the volume found and then lost nothing of.
    let raised = note(50.0, true);
    assert_eq!(raised.reads(at(50.0), RESTARTED, STEP), Noted::Goes);
    let shown = note(35.0, false).shows(at(20.0));
    assert_eq!((shown.found, shown.last), (at(50.0), at(20.0)));
    assert!(shown.seen);
}

// covers: S545
#[test]
fn a_level_the_device_rounded_is_the_one_asked_for() {
    let asked = note(35.0, false);
    // 16 steps, and one of 2 dB that the device doesn't tell.
    let coarse = Step::Position(1.0 / 16.0);
    assert_eq!(asked.reads(at(37.5), HERE, coarse), Noted::Rounded);
    assert_eq!(asked.reads(at(37.5), HERE, STEP), Noted::Rounded);
    assert_eq!(asked.reads(at(38.0), HERE, STEP), Noted::Lost);
    let low = note(9.5, false);
    assert_eq!(low.reads(at(12.5), HERE, coarse), Noted::Rounded);
    // The volume found stays lost where the fold was smaller than that.
    let small = note(48.0, false);
    assert_eq!(small.reads(at(50.0), HERE, STEP), Noted::Lost);
    assert_eq!(small.reads(at(50.0), HERE, coarse), Noted::Lost);
    // Only 0 is the 0 asked for.
    let zero = FoldNote {
        last: Level {
            position: 0.0,
            db: position_db(1.0),
        },
        ..note(0.0, false)
    };
    assert_eq!(zero.reads(at(1.0), HERE, STEP), Noted::Lost);

    let row = asked.arrival(100.0).preset_row(100.0, Some(at(37.5)));
    assert_eq!(row, 93.0);
}

// covers: S545
#[test]
fn a_level_that_cant_be_read_decides_nothing() {
    let unreadable = Level {
        position: 0.5,
        db: f64::NAN,
    };
    for note in [note(35.0, true), note(35.0, false)] {
        assert_eq!(note.reads(unreadable, NOT_ORDERLY, STEP), Noted::Stays);
        assert_eq!(note.shows(unreadable).last, note.last);
    }
}

// covers: S545
#[test]
fn a_lost_volume_takes_the_rows_down_by_that_outputs_own_db() {
    // An output whose slider reads 40 dB from 20 to 50 %, where Linux' has 23.9.
    let own = |percent: f64, db: f64| Level {
        position: percent / 100.0,
        db,
    };
    let note = FoldNote {
        found: own(50.0, -10.0),
        last: own(20.0, -50.0),
        seen: true,
    };
    let read = own(50.0, -10.0);
    let rows = note.arrival(60.0);
    for row in [100.0, 80.0, 25.0] {
        let now = rows.preset_row(row, Some(read));
        assert!((position_db(row) - position_db(now) - 40.0).abs() < 1e-6);
    }
    // Its own row in whole percents, under the level and never over it.
    assert_eq!(rows.preset_row(60.0, Some(read)), 12.0);
    assert_eq!(rows.preset_row(0.0, Some(read)), 0.0);

    // The others go on at their gain, and from there with the volume.
    let saved = SavedMaster {
        offset: Offset {
            k_db: 38.0,
            anchor_db: -48.0,
        },
        gain_db: -12.0,
        position: 0.2,
        db: Some(-50.0),
        silent: false,
    };
    let lost = note.lost_master(saved, read);
    let others = |offset, level| {
        let master = Master {
            model: MasterModel::SystemVolume,
            level,
            offset,
            muted: false,
            held: false,
        };
        20.0 * master.gains().others.log10()
    };
    assert!((others(saved.offset, note.last) + 12.0).abs() < 1e-6);
    assert!((others(lost.offset, read) + 12.0).abs() < 1e-6);
    assert!((others(lost.offset, own(45.0, -13.0)) + 15.0).abs() < 1e-6);
    assert_eq!((lost.gain_db, lost.position), (-12.0, 0.5));
    assert_eq!((lost.db, lost.silent), (Some(-10.0), false));
}

// covers: S545
#[test]
fn a_lost_0_moves_no_row_and_is_asked_for_again() {
    let note = note(0.0, true);
    assert_eq!(note.reads(at(50.0), HEADPHONES, STEP), Noted::Lost);
    assert_eq!(note.reads(at(30.0), HEADPHONES, STEP), Noted::Stays);
    let rows = note.arrival(60.0);
    assert_eq!(rows.preset_row(60.0, Some(at(50.0))), 60.0);
    assert_eq!(rows.preset_row(80.0, Some(at(50.0))), 80.0);
    let saved = SavedMaster {
        offset: Offset {
            k_db: -9.0,
            anchor_db: -27.0,
        },
        ..SavedMaster::default()
    };
    let lost = note.lost_master(saved, at(50.0));
    assert_eq!((lost.offset, lost.silent), (saved.offset, true));
    // Killed before that 0 was seen, it is lost again at any level.
    let asked = note.asks_0_again(at(50.0));
    assert_eq!(asked.reads(at(50.0), HERE, STEP), Noted::Lost);
    assert_eq!(asked.reads(at(0.0), HERE, STEP), Noted::Stays);
}

// covers: S545
#[test]
fn the_debug_log_says_what_became_of_a_volume() {
    assert_eq!(
        volume_at_launch(Some(at(35.0)), Some(at(50.0)), Some(true), None),
        "volume last seen 35.0 %, read now 50.0 %, same boot: yes, away in between: unknown"
    );
    assert_eq!(
        volume_at_launch(None, None, None, Some(false)),
        "volume last seen unknown, read now unknown, same boot: unknown, away in between: no"
    );
    assert_eq!(
        volume_on_arrival(2, STEP, Some(2), Some(Duration::from_millis(120))),
        "back, volume levels read in 500 ms: 2, step 1.00 %, volumes: 2, last write read after: \
         120 ms"
    );
    assert_eq!(
        volume_on_arrival(1, Step::Db(0.75), None, None),
        "back, volume levels read in 500 ms: 1, step 0.75 dB, volumes: unknown, last write read \
         after: unknown"
    );
}

/// Row 1 is the lowest that sounds (S502), and at volume 100 it is this loud.
const SILENCE: f64 = -120.0;

/// What the settings file and the running AudioSync know of the output.
#[derive(Clone, Copy, Debug)]
struct Known {
    note: Option<(FoldNote, usize)>,
    row: f64,
}

/// A computer with one output, after an update, and a host that keeps the
/// header's order. Every move the user makes is saved.
struct Computer {
    seed: u64,
    volume: f64,
    file: Known,
    running: bool,
    /// Whether each boot ended with a shutdown, by its number.
    orderly: Vec<bool>,
    tells_boot: bool,
    /// Its log tells of a shutdown, and it may bring back any volume without one.
    mac: bool,
    can_go_away: bool,
    /// Volumes the user has set on the new scale.
    since: Vec<f64>,
    /// How loud the user last had the speaker, in dB, and AudioSync last played it.
    had: f64,
    played: f64,
    /// A named limit makes it quieter.
    may_be_quieter: bool,
    lost: bool,
    did: Vec<String>,
}

impl Computer {
    fn below(&mut self, n: u64) -> u64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        self.seed % n
    }

    fn percent(&mut self, from: u64) -> f64 {
        (from + self.below(101 - from)) as f64
    }

    fn loudness(&self) -> f64 {
        position_db(self.volume) + position_db(self.file.row)
    }

    /// The first start after the update, killed before the write, after it or
    /// once the output showed it.
    fn folds(seed: u64) -> Computer {
        let mut pc = Computer {
            seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            volume: 0.0,
            file: Known {
                note: None,
                row: 0.0,
            },
            running: false,
            orderly: vec![true],
            tells_boot: true,
            mac: false,
            can_go_away: false,
            since: Vec::new(),
            had: 0.0,
            played: 0.0,
            may_be_quieter: false,
            lost: false,
            did: Vec::new(),
        };
        pc.tells_boot = pc.below(4) > 0;
        pc.mac = pc.below(3) == 0;
        pc.can_go_away = pc.below(2) == 0;
        (pc.volume, pc.file.row) = (pc.percent(10), pc.percent(5));
        let master = pc.percent(5);
        let before = pc.loudness() + position_db(master);
        let arrival = Arrival {
            before: Before::Update { master },
            found: at(pc.volume),
            muted: false,
            lowest_db: position_db(1.0),
            folded: false,
            row: Some(pc.file.row),
            fell_db: 0.0,
        };
        pc.did.push(format!("{} at master {master}", pc.volume));
        let asked = match arrival.lower() {
            Some(Lower::To(db)) => at(slider_at_or_below(db, pc.volume / 100.0) * 100.0),
            _ => arrival.found,
        };
        let settled = arrival.settle(Some(asked)).expect("a level");
        pc.file = Known {
            note: Some((
                FoldNote {
                    found: arrival.found,
                    last: asked,
                    seen: false,
                },
                0,
            )),
            row: settled.row.unwrap_or(pc.file.row),
        };
        pc.had = asked.db + position_db(pc.file.row);
        pc.played = pc.had;
        assert!(pc.had <= before.max(SILENCE) + 1e-6, "{pc}");
        let reached = pc.below(3);
        if reached > 0 {
            pc.volume = asked.position * 100.0;
        }
        if reached == 2 {
            pc.running = true;
            pc.shows();
        }
        pc.did.push(format!("asks {asked:?}, reached {reached}"));
        pc
    }

    fn shows(&mut self) {
        let boot = self.orderly.len() - 1;
        self.file.note = self
            .file
            .note
            .map(|(note, _)| (note.shows(at(self.volume)), boot));
    }

    /// The output is there with its volume, at a launch or as it comes back.
    fn arrives(&mut self, away: bool) {
        self.running = true;
        let Some((note, boot)) = self.file.note else {
            return self.is_as_loud();
        };
        let now = self.orderly.len() - 1;
        let since = Since {
            same_boot: self.tells_boot.then_some(boot == now),
            orderly: self.orderly[boot..now].iter().all(|orderly| *orderly),
            away,
            can_go_away: self.can_go_away,
        };
        let says = note.reads(at(self.volume), since, STEP);
        self.did.push(format!("{says:?} at {}", self.volume));
        match says {
            Noted::Stays => self.shows(),
            Noted::Goes => self.file.note = None,
            Noted::Lost if note.last.is_zero() => {
                self.file.note = Some((note.asks_0_again(at(self.volume)), now));
                if self.below(4) == 0 {
                    self.running = false;
                    return self.did.push("killed before it asks for 0".into());
                }
                self.volume = 0.0;
                self.shows();
            }
            Noted::Rounded | Noted::Lost => {
                let own = self.file.row;
                self.file.row = note.arrival(own).preset_row(own, Some(at(self.volume)));
                if says == Noted::Rounded {
                    self.shows();
                } else {
                    self.file.note = None;
                    self.lost = true;
                }
            }
        }
        self.is_as_loud();
    }

    fn is_as_loud(&mut self) {
        let now = self.loudness();
        assert!(now <= self.had.max(SILENCE) + 1e-6, "louder: {self}");
        // A row in whole percents.
        let step = position_db(self.file.row + 1.0) - position_db(self.file.row);
        assert!(
            self.may_be_quieter || now.max(SILENCE) >= self.had - step - 1e-6,
            "quieter: {self}"
        );
        (self.had, self.played, self.may_be_quieter) = (now, now, false);
    }

    /// A volume the user didn't set. Lower ones he set with AudioSync closed go
    /// with it, so the speaker plays as AudioSync last did.
    fn loses_to(&mut self, volume: f64) {
        self.volume = volume;
        self.had = self.had.max(self.played);
    }

    /// The output was gone, and keeps its volume or has the one found.
    fn forgets(&mut self) {
        if let Some((note, _)) = self.file.note
            && self.below(2) == 0
        {
            // One lower than he had it is nobody's to raise.
            self.may_be_quieter |= note.found.db < note.last.db;
            self.loses_to(note.found.position * 100.0);
        }
        self.did.push(format!("away, back at {}", self.volume));
    }

    fn restarts(&mut self) {
        self.running = false;
        let orderly = self.below(2) == 0;
        *self.orderly.last_mut().expect("a boot") = !self.mac || orderly;
        self.orderly.push(true);
        let back = self.below(if self.mac && !orderly { 4 } else { 3 });
        match back {
            0 => self.forgets(),
            1 if !self.since.is_empty() => {
                let which = self.below(self.since.len() as u64) as usize;
                self.volume = self.since[which];
                self.had = self.loudness();
                self.may_be_quieter = true;
            }
            3 if self.file.note.is_some() => {
                let third = self.percent(1);
                self.loses_to(third);
                self.may_be_quieter = true;
            }
            _ => {}
        }
        self.did.push(format!("restart, {back}: {}", self.volume));
    }

    fn step(&mut self) {
        match (self.below(5), self.running) {
            (0, _) => {
                self.volume = self.percent(0);
                self.did.push(format!("he sets {}", self.volume));
                self.since.push(self.volume);
                self.had = self.loudness();
                if self.running {
                    self.shows();
                    self.played = self.had;
                } else {
                    self.may_be_quieter = true;
                }
            }
            (1, true) => {
                self.file.row = self.percent(1);
                self.did.push(format!("row {}", self.file.row));
                self.had = self.loudness();
                self.played = self.had;
            }
            (2, _) => self.restarts(),
            (3, true) => self.running = false,
            (_, true) if self.can_go_away => {
                self.forgets();
                self.arrives(true);
            }
            (4, false) if self.can_go_away => self.forgets(),
            (_, false) => self.arrives(false),
            _ => {}
        }
    }
}

impl std::fmt::Display for Computer {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{:.2} dB, he had {:.2}, boot told {}, Mac {}, can go away {}: {:#?}",
            self.loudness(),
            self.had,
            self.tells_boot,
            self.mac,
            self.can_go_away,
            self.did
        )
    }
}

// covers: S545
#[test]
fn no_order_of_kills_restarts_moves_and_replugs_plays_louder_or_cuts_twice() {
    let mut lost = 0;
    for seed in 1..=20_000 {
        let mut pc = Computer::folds(seed);
        for _ in 0..12 {
            pc.step();
        }
        lost += usize::from(pc.lost);
    }
    assert!(lost > 1_000, "{lost}");
}
