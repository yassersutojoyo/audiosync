//! The master as the system volume (S493 to S507), swept over found volumes,
//! old masters, rows and the ranges of the three systems: what holds after a
//! first start, a key press and a default change, whatever the numbers.

use audiosync_core::policy::system_volume::*;

/// An output of one system: its curve, its lowest level above position 0 and
/// one press of a volume key.
#[derive(Clone, Copy, Debug)]
enum System {
    Mac,
    Windows,
    Linux,
}
use System::{Linux, Mac, Windows};

const STEP: f64 = 0.75;
const SLACK: f64 = 1e-3;

impl System {
    fn level(self, position: f64) -> Level {
        let db = match self {
            Mac => -63.5 * (1.0 - position),
            Windows if position <= 0.0 => -65.25,
            Windows => ((33.2 * position.log10() / STEP).round() * STEP).max(self.lowest()),
            Linux => position_db(position * 100.0),
        };
        Level { position, db }
    }

    fn at(self, db: f64) -> Level {
        let position = match self {
            Mac => 1.0 + db / 63.5,
            Windows if db <= -65.25 => 0.0,
            Windows => 10f64.powf(db / 33.2),
            Linux => 10f64.powf(db / 60.0),
        };
        Level { position, db }
    }

    fn lowest(self) -> f64 {
        match self {
            Mac => -63.5 * 0.99,
            Windows => -64.5,
            Linux => -120.0,
        }
    }

    fn key(self) -> f64 {
        match self {
            Mac => 1.0 / 16.0,
            Windows => 0.02,
            Linux => 0.05,
        }
    }

    /// Writes the fold as the host does, and the level read back.
    fn write(self, lower: Lower, found: Level) -> Level {
        let Lower::To(target) = lower else {
            return self.level(0.0);
        };
        match self {
            Mac => self.at(f64::from(target as f32)),
            Windows => {
                let rounded = |db: f64| (db / STEP).round() * STEP;
                let first = rounded(target);
                let again = fold_step_down(target, first, STEP, self.lowest());
                self.at(again.map_or(first, rounded))
            }
            Linux => self.level(slider_at_or_below(target, found.position)),
        }
    }
}

/// What the host holds, with the others' last audible gain as measured.
#[derive(Clone, Copy, Debug)]
struct Host {
    system: System,
    master: Master,
    saved: SavedMaster,
    row: Option<f64>,
    heard: Option<f64>,
}

impl Host {
    fn others_db(&self) -> Option<f64> {
        let gain = self.master.gains().others;
        assert!(gain.is_finite() && (0.0..=1.0).contains(&gain), "{self:?}");
        (gain > 0.0).then(|| 20.0 * gain.log10())
    }

    /// The default output arrives; `heard` is the others' gain before.
    fn arrive(system: System, arrival: Arrival, heard: Option<f64>) -> Host {
        let lower = arrival.lower();
        let written = lower.map(|lower| system.write(lower, arrival.found));
        let settled = arrival.settle(written).expect("settled");
        let level = written.unwrap_or(arrival.found);
        assert!(level.db <= arrival.found.db + SLACK, "raised: {arrival:?}");
        if lower != Some(Lower::Zero) {
            let silenced = level.position <= 0.0 && arrival.found.position > 0.0;
            assert!(!silenced, "silenced by the fold: {arrival:?}");
        }
        let mut host = Host {
            system,
            master: Master {
                model: MasterModel::SystemVolume,
                level,
                offset: settled.offset,
                muted: false,
                held: settled.held,
            },
            saved: settled.saved,
            row: settled.row.or(arrival.row),
            heard,
        };
        host.check();
        host.heard = host.others_db().or(heard);
        host
    }

    /// Finite values, and silence only at position 0 or while held.
    fn check(&self) {
        let offset = self.master.offset;
        assert!(offset.k_db.is_finite() && offset.anchor_db.is_finite());
        let silent = self.master.level.position <= 0.0 || self.master.held;
        assert_eq!(self.others_db().is_none(), silent, "{self:?}");
        assert_eq!(self.saved.silent, silent, "{self:?}");
    }

    /// One press of a key, `up` or down, and the most it may raise the others.
    fn press(&self, up: bool) -> Host {
        let key = if up { 1.0 } else { -1.0 } * self.system.key();
        let from = self.master.level;
        let mut host = *self;
        host.master.level = self.system.level((from.position + key).clamp(0.0, 1.0));
        host.master.held = false;
        host.saved = host.master.saved(self.saved);
        host.check();
        let Some(now) = host.others_db() else {
            return host;
        };
        let level = host.master.level.db;
        let offset = host.master.offset;
        let most = if offset == Offset::default() {
            level
        } else if let Some(heard) = self.heard {
            // From 0 the press starts at the lowest level.
            let start = from.db.max(self.system.lowest());
            let steeper = if offset.k_db < 0.0 && offset.anchor_db < -SLACK {
                (offset.anchor_db + offset.k_db) / offset.anchor_db
            } else {
                1.0
            };
            heard + (level - start).max(0.0) * steeper.max(1.0)
        } else {
            level
        };
        assert!(
            now <= most + SLACK,
            "{now} over {most}: {self:?} to {host:?}"
        );
        host.heard = Some(now);
        host
    }

    /// Another output becomes the default one.
    fn change(&self, position: f64, row: Option<f64>, folded: bool) -> Host {
        let arrival = Arrival {
            before: Before::Changed(self.saved),
            found: self.system.level(position),
            muted: false,
            lowest_db: self.system.lowest(),
            folded,
            row,
            fell_db: 0.0,
        };
        let host = Host::arrive(self.system, arrival, self.heard);
        match (self.others_db(), host.others_db()) {
            (Some(before), Some(after)) => {
                assert!((after - before).abs() < 0.5, "{self:?} to {host:?}");
            }
            (None, after) => assert_eq!(after, None, "{self:?} to {host:?}"),
            (Some(_), None) => assert!(position <= 0.0, "{self:?} to {host:?}"),
        }
        host
    }

    /// Stopped and started again with nothing moved.
    fn relaunch(&self) {
        let arrival = Arrival {
            before: Before::Same(self.saved),
            found: self.master.level,
            muted: false,
            lowest_db: self.system.lowest(),
            folded: true,
            row: self.row,
            fell_db: 0.0,
        };
        let host = Host::arrive(self.system, arrival, self.heard);
        assert_eq!(host.master.offset, self.master.offset);
        assert_eq!(host.others_db(), self.others_db());
        assert_eq!(host.saved, self.saved);
    }
}

/// The first start after the update.
fn first_start(system: System, position: f64, master: f64, row: Option<f64>) -> Host {
    let arrival = Arrival {
        before: Before::Update { master },
        found: system.level(position),
        muted: false,
        lowest_db: system.lowest(),
        folded: false,
        row,
        fell_db: 0.0,
    };
    let old = (master > 0.0).then(|| position_db(master));
    let host = Host::arrive(system, arrival, old);
    if let (Some(old), Some(now)) = (old, host.others_db()) {
        assert!((now - old).abs() < SLACK, "{arrival:?} to {host:?}");
    }
    if let (Some(old), Some(row), true) = (old, row, position > 0.0) {
        // The output itself is never louder than it was, down to row 1.
        let before = arrival.found.db + old + position_db(row);
        let now = host.master.level.db + position_db(host.row.unwrap());
        let lowest_row = host.row == Some(1.0);
        assert!(
            now <= before + SLACK || lowest_row,
            "{arrival:?} to {host:?}"
        );
    }
    host
}

// covers: S500, S502, S506
#[test]
fn no_start_key_press_or_default_change_makes_another_speaker_loud_or_silent() {
    let rows = [None, Some(0.0), Some(1.0), Some(60.0), Some(100.0)];
    let mut changes = 0;
    for system in [Mac, Windows, Linux] {
        for position in [0.0, 0.01, 0.05, 0.35, 0.7, 1.0] {
            for master in [0.0, 1.0, 27.0, 64.0, 100.0] {
                for row in rows {
                    let start = first_start(system, position, master, row);
                    let moved = [start, start.press(true), start.press(false)];
                    for host in moved {
                        host.relaunch();
                        for to in [0.0, 0.1, 0.7, 1.0] {
                            for (row, folded) in rows
                                .map(|row| (row, false))
                                .into_iter()
                                .chain([(Some(100.0), true)])
                            {
                                let next = host.change(to, row, folded);
                                next.relaunch();
                                for pressed in [next, next.press(true), next.press(false)] {
                                    let back = pressed.change(position, host.row, true);
                                    back.press(true);
                                    back.press(false);
                                    changes += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(changes, 3 * 6 * 5 * 5 * 3 * 4 * 6 * 3);
}

/// Two outputs that take turns as the default and a third that never is.
struct Turns {
    system: System,
    /// What each of the two reads in the system.
    levels: [f64; 2],
    followers: [Option<Follower>; 2],
    default: usize,
    saved: SavedMaster,
    offset: Offset,
}

impl Turns {
    fn others_db(&self) -> f64 {
        let db = self.levels[self.default];
        let master = Master {
            model: MasterModel::SystemVolume,
            level: self.system.at(db),
            offset: self.offset,
            muted: false,
            held: false,
        };
        master.saved(self.saved).gain_db.min(0.0)
    }

    /// The master moves to `db`, and the other of the two with it.
    fn moves(&mut self, db: f64) {
        self.levels[self.default] = db;
        self.saved.gain_db = self.others_db();
        let other = 1 - self.default;
        if let Some(follower) = self.followers[other] {
            self.levels[other] = follower.level_db(self.saved.gain_db);
        }
    }

    fn other_becomes_the_default(&mut self) {
        let (left, now) = (self.default, 1 - self.default);
        self.followers[left] = Some(Follower {
            own_db: self.levels[left],
            gain_db: self.saved.gain_db,
        });
        self.followers[now] = None;
        let found = self.system.at(self.levels[now]);
        let arrival = Arrival {
            before: Before::Changed(self.saved),
            found,
            muted: false,
            lowest_db: self.system.lowest(),
            folded: true,
            row: None,
            fell_db: 0.0,
        };
        let settled = arrival.settle(None).unwrap();
        self.offset = settled.offset;
        self.saved = settled.saved;
        self.default = now;
    }

    /// A stop gives the other one its level back, and the next start takes it down again.
    fn stops_and_starts(&mut self) {
        let other = 1 - self.default;
        if let Some(follower) = self.followers[other] {
            self.levels[other] = follower.own_db;
            self.levels[other] = follower.level_db(self.others_db());
        }
    }

    fn heard(&self) -> [f64; 3] {
        [self.levels[0], self.levels[1], self.others_db()]
    }
}

// covers: S529
#[test]
fn no_order_of_moves_changes_and_stops_makes_an_output_louder_than_its_user_set_it() {
    let mut random = 0x2545_f491_4f6c_dd1d_u64;
    let mut below = |end: f64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 11) as f64 / (1_u64 << 53) as f64 * end
    };
    for walk in 0..20_000 {
        let system = [Mac, Windows, Linux][walk % 3];
        let mut any = || system.at(system.level(0.05 + below(0.95)).db).db;
        let levels = [any(), any()];
        let mut turns = Turns {
            system,
            levels,
            followers: [None, None],
            default: 0,
            saved: SavedMaster::default(),
            offset: Offset::default(),
        };
        turns.saved.gain_db = turns.others_db();
        // The most each was ever set to by its user, as the default.
        let mut most = levels;
        for step in 0..12 {
            let before = turns.heard();
            let what = below(3.0) as u32;
            if what == 0 {
                let to = system.level(0.05 + below(0.95)).db;
                turns.moves(to);
                most[turns.default] = most[turns.default].max(to);
            } else {
                if what == 1 {
                    turns.other_becomes_the_default();
                } else {
                    turns.stops_and_starts();
                }
                for (now, before) in turns.heard().into_iter().zip(before) {
                    assert!(
                        (now - before).abs() < 0.1,
                        "walk {walk}, step {step}: {before} to {now} dB, {what}"
                    );
                }
            }
            for (level, most) in turns.levels.into_iter().zip(most) {
                assert!(
                    level <= most + 0.1,
                    "walk {walk}, step {step}: {level} over {most}"
                );
            }
        }
    }
}

// covers: S529
#[test]
fn an_output_that_was_the_default_follows_the_others_down_and_stops_at_its_own_level() {
    let follower = Follower {
        own_db: -18.06,
        gain_db: -18.06,
    };
    assert!((follower.level_db(-39.19) + 39.19).abs() < 1e-9);
    assert_eq!(follower.level_db(-18.06), -18.06);
    assert_eq!(follower.level_db(-18.06 - 1e-9), -18.06);
    assert_eq!(follower.level_db(0.0), -18.06);
    let from_older = Follower {
        gain_db: f64::NEG_INFINITY,
        ..follower
    };
    assert!((from_older.level_db(-10.0) + 28.06).abs() < 1e-9);
    // Written and not shown yet, with a louder one before it shown on the way, shown, and refused.
    assert_eq!(follower_gain_db(-39.0, -18.0, Some(-18.0)), 0.0);
    assert_eq!(follower_gain_db(-39.0, -18.0, Some(-48.0)), -21.0);
    assert_eq!(follower_gain_db(-39.0, -10.0, Some(-18.0)), -8.0);
    assert_eq!(follower_gain_db(-39.0, -39.5, None), 0.0);
    assert_eq!(follower_gain_db(-39.0, -18.0, None), -21.0);
    assert_eq!(
        follower_gain_db(f64::NEG_INFINITY, f64::NEG_INFINITY, None),
        0.0
    );
    assert_eq!(follower_row(100.0, -21.0), 44.0);
    assert_eq!(follower_row(1.0, -60.0), 1.0);
    assert_eq!(follower_row(0.0, -60.0), 0.0);
}
