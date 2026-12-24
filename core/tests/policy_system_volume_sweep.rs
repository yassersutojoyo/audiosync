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
