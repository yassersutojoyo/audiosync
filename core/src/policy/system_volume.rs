//! The master as the system volume of the default output (S493 to S507, S545).
//!
//! The host reads and writes the system's volumes; this module decides. D(v)
//! is the default output's slider position in dB as the system applies it,
//! mute left out. An [`Offset`] ties every other speaker's gain to D(v): it
//! changes only in [`Arrival::settle`], never on a move of v. Position 0 is a
//! flag like the mute and never enters a dB value, whatever dB the system
//! reports there.

use std::time::Duration;

use super::device_volume::DeviceVolume;
use crate::volume::{DEFAULT_LOCAL_POSITION, MAX_POSITION, clamp_position};

/// What the master is while a default output plays (S493, S505).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MasterModel {
    /// The default output's own volume.
    SystemVolume,
    /// The silent stand-in's slider, as a gain on every speaker.
    StandInGain,
    /// AudioSync's own master, as a gain on every speaker.
    InAppMaster,
}

/// The model for a default output whose volume is `readable` (with the mirror
/// also written and read back, S498), and whether a stand-in is the system's
/// default (S504, S505).
pub fn model(readable: bool, stand_in: bool) -> MasterModel {
    match (readable, stand_in) {
        (true, _) => MasterModel::SystemVolume,
        (false, true) => MasterModel::StandInGain,
        (false, false) => MasterModel::InAppMaster,
    }
}

/// The dB of a master or row position, 0 to 100, on the S70 curve; 0 is −∞.
pub fn position_db(position: f64) -> f64 {
    60.0 * (clamp_position(position) / 100.0).log10()
}

/// The master position, 0 to 100, that gives min(0, `gain_db`): what a change
/// into S505 writes.
pub fn master_for_gain(gain_db: f64) -> f64 {
    clamp_position(100.0 * 10f64.powf(capped(gain_db) / 60.0))
}

/// min(0, `gain_db`), keeping a value that isn't a number.
fn capped(gain_db: f64) -> f64 {
    if gain_db > 0.0 { 0.0 } else { gain_db }
}

/// A slider as the host reads it: its position, 0 to 1, and D(v) in dB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub position: f64,
    pub db: f64,
}

impl Level {
    fn is_zero(&self) -> bool {
        self.position.is_nan() || self.position <= 0.0
    }

    fn is_readable(&self) -> bool {
        self.is_zero() || self.db.is_finite()
    }
}

/// The line from D(v) to the other speakers' gain (S500).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offset {
    /// K.
    pub k_db: f64,
    /// D_a, D(v) as the offset was set.
    pub anchor_db: f64,
}

impl Offset {
    /// g at D(v) = `db`, before its ceiling: D(v) + K, and above the anchor
    /// of a negative K the line that reaches 0 dB at D(v) = 0.
    fn gain_db(&self, db: f64) -> f64 {
        if self.k_db < 0.0 && self.anchor_db < -DB_SLACK && db > self.anchor_db {
            (self.anchor_db + self.k_db) * db / self.anchor_db
        } else {
            db + self.k_db
        }
    }
}

/// The master as it stands. In the two gain models the level is the master's
/// position alone, and the dB and the offset aren't used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Master {
    pub model: MasterModel,
    pub level: Level,
    pub offset: Offset,
    /// The default output, or the stand-in, is muted.
    pub muted: bool,
    /// [`Settled::held`], until the user's next volume move or unmute.
    pub held: bool,
}

/// The linear gains the master puts on top of the rows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MasterGains {
    pub default_output: f64,
    pub others: f64,
}

impl Master {
    fn gain_db(&self) -> f64 {
        match self.model {
            MasterModel::SystemVolume => self.offset.gain_db(self.level.db),
            MasterModel::StandInGain | MasterModel::InAppMaster => {
                position_db(self.level.position * 100.0)
            }
        }
    }

    /// The gains for this master (S494, S500, S505); a level that isn't a
    /// number is silence.
    pub fn gains(&self) -> MasterGains {
        let gain = 10f64.powf(capped(self.gain_db()) / 20.0);
        let silent = self.muted || self.level.is_zero();
        let heard = |silent: bool| {
            if silent || gain.is_nan() { 0.0 } else { gain }
        };
        MasterGains {
            default_output: match self.model {
                MasterModel::SystemVolume => 1.0,
                MasterModel::StandInGain => heard(silent),
                MasterModel::InAppMaster => heard(self.level.is_zero()),
            },
            others: heard(silent || self.held),
        }
    }

    /// What the host keeps after every move, given what it kept before, and
    /// stores at a stop (S506): at position 0, g stays the last one above it.
    pub fn saved(&self, last: SavedMaster) -> SavedMaster {
        let zero = self.level.is_zero();
        SavedMaster {
            offset: self.offset,
            // A held gain was never heard.
            gain_db: if zero || self.held {
                last.gain_db
            } else {
                self.gain_db()
            },
            position: self.level.position,
            db: self.level.db.is_finite().then_some(self.level.db),
            silent: zero || self.held,
        }
    }
}

/// What the host stores, as plain numbers, beside the ID of the default
/// output it belongs to and the IDs of the outputs already folded (S506).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SavedMaster {
    pub offset: Offset,
    /// g at the last position above 0; not finite while none is known.
    pub gain_db: f64,
    pub position: f64,
    /// D(v) with that position; none where it wasn't kept.
    pub db: Option<f64>,
    /// The other speakers were silent at position 0, or still held so.
    pub silent: bool,
}

impl SavedMaster {
    /// Whether `now` is another level than the one kept (S506). At the top
    /// of the slider only the dB tells levels apart (Linux above 100 %).
    pub fn moved_to(&self, now: Level) -> bool {
        let top = |position: f64| position >= 1.0 - POSITION_SLACK;
        (self.position - now.position).abs() > POSITION_SLACK
            || (top(self.position)
                && top(now.position)
                && self.db.is_some_and(|db| (db - now.db).abs() > DB_SLACK))
    }
}

impl Default for SavedMaster {
    fn default() -> SavedMaster {
        SavedMaster {
            offset: Offset::default(),
            gain_db: f64::NEG_INFINITY,
            position: 0.0,
            db: None,
            silent: false,
        }
    }
}

/// Where an arriving default output comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Before {
    /// A fresh install (S503).
    FreshInstall,
    /// The first start after the update, with the old master, 0 to 100.
    Update { master: f64 },
    /// The same output, under the system volume model, as at the last stop.
    Same(SavedMaster),
    /// Another output, or another model before.
    Changed(SavedMaster),
}

/// A default output with a readable volume, at a start or a change (S502, S506).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrival {
    pub before: Before,
    pub found: Level,
    /// The output was found muted; it counts only for the notice.
    pub muted: bool,
    /// The output's lowest level above position 0, in dB.
    pub lowest_db: f64,
    /// This output went through [`settle`](Arrival::settle) before.
    pub folded: bool,
    /// The output's own row, 0 to 100, when it was ever heard through it;
    /// none for one met for the first time or that only played direct.
    pub row: Option<f64>,
    /// [`turned_down`] while the fold waited: the others come in that much
    /// lower.
    pub fell_db: f64,
}

/// How far the user turned the output down, in dB at or below 0, from
/// `began`, its level as the fold began to wait (S502). Turning it up is the
/// computer's own, and at position 0 the others are silent anyway.
pub fn turned_down(began: Level, now: Level) -> f64 {
    if began.is_zero() || now.is_zero() {
        0.0
    } else {
        (now.db - began.db).min(0.0)
    }
}

/// A volume for the host to write.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lower {
    /// The highest level at or below this dB.
    To(f64),
    /// Slider position 0.
    Zero,
}

/// The one-time notice of an arrival (S507).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Notice {
    #[default]
    None,
    /// The system volume shows a lower number and sounds the same.
    LowerNumber,
    /// The other speakers are silent, since the output is muted or at
    /// position 0 at the first start after the update.
    Silent,
}

/// What an arrival leaves. The output counts as folded from here on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settled {
    pub offset: Offset,
    /// The other speakers stay silent until the user's next volume move or
    /// unmute (S506).
    pub held: bool,
    /// What the host keeps from here, to pass to [`Master::saved`].
    pub saved: SavedMaster,
    /// The output's new row, or `None` to leave it.
    pub row: Option<f64>,
    pub notice: Notice,
}

/// Slack for float error when a position is rounded down.
const ROUND_SLACK: f64 = 1e-6;

/// Slack in dB for a level read back as a float32.
const DB_SLACK: f64 = 1e-3;

/// Slack for a slider position stored and read again.
const POSITION_SLACK: f64 = 1e-4;

impl Arrival {
    /// min(0, g); `None` when the others were silent and no g is known.
    fn gain_db(&self) -> Option<f64> {
        let gain = match self.before {
            Before::FreshInstall | Before::Same(_) => 0.0,
            Before::Update { master } => position_db(master),
            Before::Changed(saved) => capped(saved.gain_db),
        };
        gain.is_finite().then_some(gain)
    }

    /// The old master was 0, so everything was silent.
    fn all_silent_before(&self) -> bool {
        matches!(self.before, Before::Update { .. }) && self.gain_db().is_none()
    }

    /// The row to fold, for an output whose row is folded now. At row 0 only
    /// that output was silent, so it has none, unless the old master was 0
    /// and everything was.
    fn folding_row(&self) -> Option<f64> {
        let arrives = matches!(self.before, Before::Update { .. } | Before::Changed(_));
        self.row.filter(|row| {
            arrives
                && !self.folded
                && !self.found.is_zero()
                && (*row > 0.0 || self.all_silent_before())
        })
    }

    /// D_t; −∞ is slider position 0.
    fn target_db(&self) -> Option<f64> {
        self.folding_row().map(|row| {
            if self.all_silent_before() {
                f64::NEG_INFINITY
            } else {
                self.found.db + self.gain_db().unwrap_or(0.0) + position_db(row)
            }
        })
    }

    /// What the host lowers the output's volume to before
    /// [`settle`](Arrival::settle); `None` writes nothing (S502 step 2).
    pub fn lower(&self) -> Option<Lower> {
        // Without an offset to settle on, nothing may be written either.
        self.settle(None)?;
        match self.target_db()? {
            f64::NEG_INFINITY => Some(Lower::Zero),
            target => {
                // Position 0 would silence the others too.
                let target = target.max(self.lowest_db);
                (target < self.found.db - DB_SLACK).then_some(Lower::To(target))
            }
        }
    }

    /// The offset, the row and the notice, from the level read back after a
    /// write of [`lower`](Arrival::lower), `None` without one. `None` when a
    /// level above position 0 isn't a finite dB: no offset fits one.
    pub fn settle(&self, read_back: Option<Level>) -> Option<Settled> {
        let level = read_back.unwrap_or(self.found);
        let gain = self.gain_db().map(|gain| gain + self.fell_db);
        let at = |gain: f64, db: f64| Offset {
            k_db: gain - db,
            anchor_db: db,
        };
        let offset = match (self.before, gain) {
            (Before::FreshInstall, _) => Offset::default(),
            (Before::Same(saved), _) => saved.offset,
            (_, Some(gain)) if !level.is_zero() => at(gain, level.db),
            // No level to keep: the others never come in above the slider's own.
            _ => Offset::default(),
        };
        let held = match self.before {
            Before::FreshInstall => false,
            Before::Update { .. } => gain.is_none() && !level.is_zero(),
            Before::Same(saved) => saved.silent && !saved.moved_to(level),
            Before::Changed(saved) => saved.silent,
        };
        let row = match (self.before, self.target_db()) {
            (Before::Same(_), _) => None,
            (Before::FreshInstall, _) => Some(100.0),
            // An old master of 0 leaves no remainder, even when the write to 0 was refused.
            (_, Some(target))
                if target.is_finite() && !level.is_zero() && target < level.db - DB_SLACK =>
            {
                // Row 0 would silence the output.
                let row = (master_for_gain(target - level.db) + ROUND_SLACK).floor();
                Some(row.max(1.0))
            }
            (_, Some(_)) => (self.row != Some(0.0)).then_some(100.0),
            _ => {
                let first = !self.folded && (self.row.is_none() || self.found.is_zero());
                (first && self.row != Some(0.0)).then_some(100.0)
            }
        };
        let master = Master {
            model: MasterModel::SystemVolume,
            level,
            offset,
            muted: false,
            held,
        };
        let kept = |saved: SavedMaster| saved.gain_db + self.fell_db;
        let now = offset.gain_db(level.db);
        let last = SavedMaster {
            gain_db: match self.before {
                Before::FreshInstall => f64::NEG_INFINITY,
                Before::Update { .. } => gain.unwrap_or(f64::NEG_INFINITY),
                // Turned down during the silence: the others come back at this
                // level. Where nobody moved it, K gives min(0, g) here.
                Before::Same(saved)
                    if held && !level.is_zero() && now < capped(kept(saved)) - DB_SLACK =>
                {
                    now
                }
                Before::Same(saved) | Before::Changed(saved) => kept(saved),
            },
            ..SavedMaster::default()
        };
        let readable = |level: Level| level.is_zero() || level.db.is_finite();
        (readable(self.found) && readable(level)).then_some(Settled {
            offset,
            held,
            saved: master.saved(last),
            row,
            notice: if matches!(self.before, Before::Update { .. })
                && (self.muted || level.is_zero())
            {
                Notice::Silent
            } else if self.target_db().is_some() && level.db < self.found.db - DB_SLACK {
                Notice::LowerNumber
            } else {
                Notice::None
            },
        })
    }

    /// The output's row once its volume reads `now`, with the row at `row` and
    /// the volume at `last` until then (S502). One the user set since goes on
    /// from there by what the volume moved, and nobody hears a difference.
    pub fn moved_row(&self, row: f64, last: Level, now: Level) -> f64 {
        let given = |level| self.settle(Some(level)).and_then(|settled| settled.row);
        if given(last) == Some(row) {
            return given(now).unwrap_or(row);
        }
        let fell_db = last.db - now.db;
        if last.is_zero() || now.is_zero() || fell_db == 0.0 || !fell_db.is_finite() {
            row
        } else {
            master_for_gain(position_db(row) + fell_db)
        }
    }

    /// The row a preset keeps for this output, `row` before (S516): above it
    /// by what the fold took out of the output's volume, as read back, and as
    /// it was at volume 0 or one with no level.
    pub fn preset_row(&self, row: f64, read_back: Option<Level>) -> f64 {
        let level = read_back.unwrap_or(self.found);
        let arrival = Arrival {
            row: Some(row),
            ..*self
        };
        match arrival.target_db() {
            Some(target) if target.is_finite() && level.db.is_finite() && !level.is_zero() => {
                // The output's own row goes on matching it (S253).
                let own = (self.row == Some(row)).then(|| self.settle(read_back));
                let own = own.flatten().and_then(|settled| settled.row);
                own.unwrap_or_else(|| master_for_gain(target - level.db))
            }
            _ => row,
        }
    }

    /// Whether the output is above 0 with no gain of the others known, so
    /// nothing carries a preset's own master and each gives up the whole of it
    /// (S516): the others come in at the output's own level (S506).
    pub fn loses_the_old_master(&self, read_back: Option<Level>) -> bool {
        matches!(self.before, Before::Update { .. } | Before::Changed(_))
            && self.gain_db().is_none()
            && !read_back.unwrap_or(self.found).is_zero()
    }
}

/// How far above the level asked for a coarse device may stand (S545).
const COARSE_DB: f64 = 2.0;

/// What the save before a fold's write keeps of it (S545), beside the output's
/// ID and jack and the computer's boot. Both levels are the output's own, in its
/// own dB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoldNote {
    /// The volume read right before the write.
    pub found: Level,
    /// The volume asked for, and once `seen` the last one the output showed.
    /// Where a position isn't known before the write (Windows), any above 0.
    pub last: Level,
    pub seen: bool,
}

/// What may have happened to an output's volume since its note was saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Since {
    /// None where the system doesn't tell.
    pub same_boot: Option<bool>,
    /// Every boot since then is known to have ended with a shutdown. Only a
    /// Mac asks; the other hosts pass true.
    pub orderly: bool,
    /// The output, or its jack, just came back while AudioSync runs.
    pub away: bool,
    /// Anything but the built-in speakers, also where that isn't told.
    pub can_go_away: bool,
}

/// The output's step, in the unit its driver divides evenly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// Of the slider, 0 to 1.
    Position(f64),
    Db(f64),
}

impl Step {
    /// Where `level` lies in that unit; position 0 is under every other.
    fn place(self, level: Level) -> f64 {
        match self {
            _ if level.is_zero() => f64::NEG_INFINITY,
            Step::Db(_) => level.db,
            // Linux goes on above 100 % in dB alone.
            Step::Position(_) if level.position >= 1.0 - POSITION_SLACK && level.db > 0.0 => {
                10f64.powf(level.db / 60.0)
            }
            Step::Position(_) => level.position,
        }
    }

    fn same(self, a: Level, b: Level) -> bool {
        let half = match self {
            Step::Position(step) => (step / 2.0).max(POSITION_SLACK),
            Step::Db(step) => (step / 2.0).max(DB_SLACK),
        };
        (a.is_zero() && b.is_zero()) || (self.place(a) - self.place(b)).abs() <= half
    }
}

/// What an output's reading says of its note (S545's table).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Noted {
    /// No row moves, and the note goes on with [`FoldNote::shows`].
    Stays,
    /// As `Stays`, but the rows and K count from the level read, which is the
    /// one asked for as the device rounded it.
    Rounded,
    /// A later boot kept the volume, so the note goes.
    Goes,
    /// The lower volume is lost. The rows ([`FoldNote::arrival`]) and K
    /// ([`FoldNote::lost_master`]) count from the level read, and the note
    /// goes. Where the last one is 0, no row carries it: 0 is asked for again,
    /// with [`FoldNote::asks_0_again`].
    Lost,
}

impl FoldNote {
    /// What to do about `read`, one of the levels the output reads within
    /// [`LATE_WRITE`] of its first at a launch or as it comes back.
    pub fn reads(&self, read: Level, since: Since, step: Step) -> Noted {
        let higher = !read.is_zero() && (self.last.is_zero() || read.db > self.last.db + DB_SLACK);
        let kept = step.same(read, self.last);
        if !read.is_readable() || !higher || (self.seen && kept) {
            let goes = kept && since.same_boot == Some(false);
            return if goes { Noted::Goes } else { Noted::Stays };
        }
        if !self.seen {
            let over = read.db - self.last.db;
            let nearer = over < (read.db - self.found.db).abs();
            let rounded = nearer && !self.last.is_zero() && (kept || over <= COARSE_DB);
            return if rounded { Noted::Rounded } else { Noted::Lost };
        }
        let back = step.same(read, self.found);
        let later = since.same_boot != Some(true);
        if (back && (later || since.away || since.can_go_away)) || (later && !since.orderly) {
            Noted::Lost
        } else {
            Noted::Stays
        }
    }

    /// The note while 0 is asked for again over `read`.
    pub fn asks_0_again(self, read: Level) -> FoldNote {
        FoldNote {
            found: read,
            seen: false,
            ..self
        }
    }

    /// The note with `read` as the last volume the output showed.
    pub fn shows(self, read: Level) -> FoldNote {
        let last = if read.is_readable() { read } else { self.last };
        FoldNote {
            last,
            seen: true,
            ..self
        }
    }

    /// The loss as an arrival whose write came back at another level, for the
    /// output's own row: its [`preset_row`](Arrival::preset_row) takes that row
    /// and the presets' ones down by D(read) - D(last), and at 0 leaves them.
    pub fn arrival(&self, own_row: f64) -> Arrival {
        Arrival {
            before: Before::Changed(SavedMaster {
                gain_db: 0.0,
                ..SavedMaster::default()
            }),
            found: self.last,
            muted: false,
            lowest_db: f64::NEG_INFINITY,
            folded: false,
            row: Some(own_row),
            fell_db: 0.0,
        }
    }

    /// The saved master with K counted from `read`, where it is this output's:
    /// the others keep their gain, or their silence at 0.
    pub fn lost_master(&self, saved: SavedMaster, read: Level) -> SavedMaster {
        let gain_db = capped(saved.offset.gain_db(self.last.db));
        SavedMaster {
            offset: if self.last.is_zero() {
                saved.offset
            } else {
                Offset {
                    k_db: gain_db - read.db,
                    anchor_db: read.db,
                }
            },
            position: read.position,
            db: Some(read.db),
            silent: saved.silent || self.last.is_zero(),
            ..saved
        }
    }
}

/// What the debug log says of an output's volume at a launch (S545), in the
/// same words on every system. `None` is what isn't known, as the last volume
/// of a note never seen.
pub fn volume_at_launch(
    last: Option<Level>,
    now: Option<Level>,
    same_boot: Option<bool>,
    away: Option<bool>,
) -> String {
    let percent = |level: Option<Level>| {
        level.map_or("unknown".to_owned(), |level| {
            format!("{:.1} %", level.position * 100.0)
        })
    };
    let says = |known: Option<bool>| match known {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    };
    format!(
        "volume last seen {}, read now {}, same boot: {}, away in between: {}",
        percent(last),
        percent(now),
        says(same_boot),
        says(away)
    )
}

/// What the debug log says of an output [`LATE_WRITE`] after it came back
/// (S545): how many levels it read, its step, whether it has one volume or one
/// per channel, and how long AudioSync's last write there took to read.
pub fn volume_on_arrival(
    levels: usize,
    step: Step,
    channels: Option<usize>,
    shown: Option<Duration>,
) -> String {
    let step = match step {
        Step::Position(step) => format!("{:.2} %", step * 100.0),
        Step::Db(step) => format!("{step:.2} dB"),
    };
    let channels = channels.map_or("unknown".to_owned(), |channels| channels.to_string());
    let shown = shown.map_or("unknown".to_owned(), |shown| {
        format!("{} ms", shown.as_millis())
    });
    format!(
        "back, volume levels read in {} ms: {levels}, step {step}, volumes: {channels}, last \
         write read after: {shown}",
        LATE_WRITE.as_millis()
    )
}

/// The in-app master position this version left the other speakers at (S516):
/// `left`, where it had AudioSync's own ([`master_for_older`]), or at 0 their
/// last gain. 100 while they are silent, since they may come in at the
/// system volume's own level then.
pub fn others_position(left: f64, last: SavedMaster) -> f64 {
    if last.silent || !last.gain_db.is_finite() {
        MAX_POSITION
    } else if left > 0.0 {
        left
    } else {
        master_for_gain(last.gain_db)
    }
}

/// AudioSync's own master as the settings keep it for older versions (S516):
/// where the other speakers are heard under the master `now`, 0 while they
/// are silent. `here` says `last` is of the same output; on another one they
/// keep the gain they had, and with no volume to read never more than
/// AudioSync's own master there.
pub fn master_for_older(last: SavedMaster, now: Master, here: bool) -> f64 {
    let gain_db = match now.model {
        MasterModel::SystemVolume if here => last.offset.gain_db(now.level.db),
        MasterModel::SystemVolume => last.gain_db,
        MasterModel::StandInGain | MasterModel::InAppMaster => last.gain_db.min(now.gain_db()),
    };
    let held = if here { now.held } else { last.silent };
    if held || now.muted || now.level.is_zero() {
        0.0
    } else {
        master_for_gain(gain_db)
    }
}

/// The old master for S502 to fold once more, after an older version ran
/// (S516): it left the in-app master at `found` and not at `left`, where this
/// one had. Never above where the others played in this one.
pub fn master_after_older(left: f64, found: f64, last: SavedMaster) -> Option<f64> {
    ((left - found).abs() > ROUND_SLACK).then(|| found.min(others_position(left, last)))
}

/// The second write when a driver rounded the fold up: one step under
/// `read_back_db`, down to the device's `lowest_db`; `None` when the first
/// write holds (S502 step 2).
pub fn fold_step_down(
    target_db: f64,
    read_back_db: f64,
    step_db: f64,
    lowest_db: f64,
) -> Option<f64> {
    (read_back_db > target_db + DB_SLACK && read_back_db > lowest_db)
        .then(|| (read_back_db - step_db).max(lowest_db))
}

/// The slider position, 0 to 1, at or below `target_db` in whole percents, on
/// Linux (S502 step 2). It stops at 1 %, since 0 is silence, and never goes
/// over `found`.
pub fn slider_at_or_below(target_db: f64, found: f64) -> f64 {
    let percent = (master_for_gain(target_db) + ROUND_SLACK).floor().max(1.0);
    (percent / 100.0).min(found)
}

/// Which of the stand-in's readings are the user's moves, to copy to the
/// replaced speaker (S496). A master moved in AudioSync is written to both by
/// the host.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mirror {
    /// AudioSync's writes that may still show, oldest first, with their time.
    /// Kept by age alone: a long drag's events lag up to [`LATE_WRITE`], so any
    /// fixed count drops writes whose echo is still on its way.
    written: Vec<(DeviceVolume, Duration)>,
}

/// How long a write may take to show. After it a reading is the user's.
pub const LATE_WRITE: Duration = Duration::from_millis(500);

/// How far a device may round a position it was given.
const ROUNDED: f64 = 0.02;

impl Mirror {
    /// AudioSync wrote `value` to the stand-in at `now` on the host's clock
    /// (Linux, whose events carry no tag).
    pub fn wrote(&mut self, value: DeviceVolume, now: Duration) {
        self.forget_old(now);
        self.written.push((value, now));
    }

    /// The stand-in reads `value` at `now`: what to copy, or `None` for
    /// AudioSync's own write, `tagged` so on Windows or equal to one written
    /// on Linux in the last [`LATE_WRITE`] that no later one was seen after.
    /// The first other value forgets them, so the user can come back to one.
    pub fn seen(
        &mut self,
        value: DeviceVolume,
        tagged: bool,
        now: Duration,
    ) -> Option<DeviceVolume> {
        if tagged {
            return None;
        }
        self.forget_old(now);
        if let Some(at) = self.written.iter().position(|(own, _)| *own == value) {
            self.written.drain(..at);
            return None;
        }
        *self = Mirror::default();
        Some(value)
    }

    /// Whether `value` is a write of AudioSync's that the device may have
    /// rounded. As in [`Mirror::seen`], it drops the older writes, or all.
    pub fn echoes(&mut self, value: DeviceVolume, now: Duration) -> bool {
        self.forget_old(now);
        let own = |(own, _): &(DeviceVolume, _)| {
            own.muted == value.muted
                && own.volume.zip(value.volume).is_some_and(|(own, value)| {
                    // A device rounds nothing to or from 0.
                    (own > 0.0) == (value > 0.0) && (own - value).abs() <= ROUNDED
                })
        };
        let at = self.written.iter().position(own);
        let end = at.unwrap_or(self.written.len());
        self.written.drain(..end);
        at.is_some()
    }

    /// The writes that may still show at `now` may for `time` more (S502).
    pub fn outlast(&mut self, now: Duration, time: Duration) {
        self.forget_old(now);
        for (_, at) in &mut self.written {
            *at = now + time - LATE_WRITE;
        }
    }

    /// Whether a write that leaves the mute at `muted` may still show.
    pub fn may_show_mute(&mut self, muted: bool, now: Duration) -> bool {
        self.forget_old(now);
        self.written.iter().any(|(own, _)| own.muted == Some(muted))
    }

    fn forget_old(&mut self, now: Duration) {
        self.written
            .retain(|(_, at)| now.saturating_sub(*at) <= LATE_WRITE);
    }
}

/// A new network speaker's row (S503): 12 dB under full on the −30 + 0.3 × s
/// line, with `gain_db`, the others' gain now, on top.
pub fn first_network_row(gain_db: f64) -> f64 {
    clamp_position(DEFAULT_LOCAL_POSITION - capped(gain_db) / 0.3)
}

/// A new local output's row (S503): as loud as row 60 with no gain on top.
pub fn first_local_row(gain_db: f64) -> f64 {
    clamp_position(DEFAULT_LOCAL_POSITION * 10f64.powf(-capped(gain_db) / 60.0))
}
