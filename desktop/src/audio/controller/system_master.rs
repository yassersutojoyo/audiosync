//! The master as the default output's system volume (S493 to S507): which
//! output that is, its arrival, the mirror on the silent stand-in, and the
//! gains of the other speakers. The core decides every value.

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::master_mute::{system_unmute_keeps, system_unmute_to};
use audiosync_core::policy::system_volume::{
    Arrival, Before, LATE_WRITE, Level, Lower, Master, MasterModel, Mirror, Notice, Offset,
    SavedMaster, Settled, first_local_row, first_network_row, follower_gain_db, master_for_gain,
    master_for_older, model, position_db, turned_down,
};

use super::device_volume::{device_volume, outcome};
use super::{Controller, Driver, ROUTING_INTERVAL, label};
use crate::audio::backend::{BackendError, BackendEvent};
use crate::audio::default_output::{DefaultSwitch, MirrorStart, Record, Role, StandInVolume};
use crate::audio::system_master::{
    FoldSaver, MasterNotice, MasterSilence, MasterView, RowFold, StoredMaster, UnmuteLevels,
};
use following::Following;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

mod following;

/// An output's own volume as the master reads it (S499).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterReading {
    pub level: Level,
    pub muted: bool,
    /// Whether `muted` was read, beside a level that was.
    pub mute_known: bool,
    /// The lowest level above position 0, in dB.
    pub lowest_db: f64,
    /// [`EndpointVolume::hands_free`](crate::audio::routing::EndpointVolume::hands_free).
    pub hands_free: bool,
}

/// The default output the user hears.
#[derive(Clone, Debug, PartialEq)]
struct Heard {
    output: String,
    /// The silent endpoint whose slider the system shows in its place.
    stand_in: Option<String>,
    listed: bool,
    streaming: bool,
}

struct Live {
    heard: Heard,
    master: Master,
    mirror: Mirror,
    /// The output heard last read as muted, which counts while a write
    /// hasn't shown.
    still_muted: bool,
    /// The level last read isn't the one asked for yet, so the gain at it is
    /// none to keep (S506).
    late: bool,
    /// The speaker refused the stand-in's last move, which the next check
    /// writes again (S496).
    owed: bool,
    /// The stand-in's last reading taken for AudioSync's own write: the
    /// user's after all when it still stands once the write had its time.
    ignored: Option<(DeviceVolume, Duration)>,
    /// The user moved or unmuted the volume, at rest too.
    turned: bool,
}

/// The fold's one write (S502), until the output shows it.
#[derive(Clone, Copy, Debug)]
struct Fold {
    arrival: Arrival,
    /// What the output reads once the write is through.
    target: Level,
    /// The dB of that is computed, where the system's own curve is only read (S499).
    guessed: bool,
    /// That is the level its user set right before it (S502).
    asked: bool,
    /// The level the offset and the row were settled on.
    settled_on: Level,
    /// The user has moved the master since, to `moved` where AudioSync wrote it.
    closed: bool,
    moved: Option<f64>,
    at: Duration,
    /// When its output was last seen unplugged, which may lose the write.
    gone: Option<Duration>,
    /// The level it is back at, which the system may still change until it is
    /// the one found.
    back: Option<Level>,
}

/// How long a fold that didn't show may still come.
const LATE_FOLD: Duration = Duration::from_secs(5);

/// The slider since the last fold, while what was asked before it may still
/// show (S502).
#[derive(Clone, Copy, Debug)]
struct SinceFold {
    /// The highest position the offset was settled on or moved to since.
    top: f64,
    at: Duration,
}

/// The last position and mute AudioSync wrote to the output heard, while
/// the write may still show.
#[derive(Clone, Copy, Debug)]
struct Asked {
    position: f64,
    muted: bool,
    /// The output has shown it, so it lands on no other jack.
    shown: bool,
    /// An earlier level hadn't shown when this was asked, and may still pass.
    follows_late: bool,
    /// Asked before the session, when the user still saw this output's slider.
    at_rest: bool,
    /// Asked as it followed the others down: until it shows, or if it never
    /// does, no other speaker moves (S525).
    followed: Option<Followed>,
    at: Duration,
}

/// The level AudioSync wrote to an output beside another, in dB, if any, the
/// loudest before it that may still pass, and what AudioSync's gain takes
/// until it shows the first.
#[derive(Clone, Copy, Debug)]
struct Followed {
    db: Option<f64>,
    older_db: f64,
    cover_db: f64,
    /// No level was written with the mute it still has to show.
    mute_alone: bool,
}

impl Followed {
    /// The output reads `reads_db`: the gain takes what is still missing.
    fn reads(&mut self, reads_db: f64) {
        // Writes show in order, so none before that one passes any more.
        if (reads_db - self.older_db).abs() < 1.0 {
            self.older_db = f64::NEG_INFINITY;
        }
        let loudest_db = reads_db.max(self.older_db);
        let missing = |db| follower_gain_db(db, loudest_db, None);
        self.cover_db = self.db.map_or(0.0, missing);
    }
}

/// A device that changes jacks swaps its volume with the port, in either
/// order and within this time (S506).
const PORT_SWAP: Duration = Duration::from_millis(500);

/// A volume change that may have been the user's or a port's whose change
/// is still to come.
#[derive(Clone, Copy, Debug)]
struct BeforeSwap {
    /// What was kept before it.
    kept: SavedMaster,
    /// The level changed, not the mute alone.
    level: bool,
    at: Duration,
}

/// The port changed, and its level and its mute may still follow, one by one
/// and the level a channel at a time.
#[derive(Clone, Copy, Debug)]
struct PortSwapped {
    at: Duration,
    mute: bool,
    /// The others' gain after a level right before, if that was the user's.
    moved: Option<f64>,
}

/// A fold that waits for the output heard to give way to the first speaker
/// (S502).
#[derive(Clone, Copy, Debug)]
struct Wait {
    /// The master the others had.
    master: f64,
    /// The output's level as it began, or the first one above 0 since.
    began: Level,
}

impl Wait {
    /// The others' gain with the output at `now`: they go down with it, and
    /// never up.
    fn gain_db(&self, now: Level) -> f64 {
        position_db(self.master) + turned_down(self.began, now)
    }
}

/// The lower of two gains in dB, or the one that is known.
fn quieter(a: f64, b: f64) -> f64 {
    match (a.is_finite(), b.is_finite()) {
        (false, _) => b,
        (_, false) => a,
        _ => a.min(b),
    }
}

/// The master's state in the controller.
pub(super) struct SystemMaster {
    /// The output the system's sound went to at the last stop, or was on at the
    /// launch, while others still wait for their level (S527).
    stopped_on: Option<String>,
    /// None until the first start after the update.
    pub(super) stored: Option<StoredMaster>,
    /// AudioSync's own master, 0 to 100, for an output without a readable
    /// volume (S505).
    pub(super) in_app: f64,
    live: Option<Live>,
    fold_waits: Option<Wait>,
    checked: Option<Instant>,
    /// The next check takes what a late settings file had, as at a launch or
    /// a start.
    renews: bool,
    /// The others' gain in dB in a session since the user moved the volume,
    /// which a settings file read only then never raises (S212).
    turned: Option<f64>,
    notice: Option<MasterNotice>,
    /// What the master read before the output heard came, for the notice (S507).
    old_number: f64,
    /// What the windows were last told: the position and the rest.
    told: Option<(f64, MasterView)>,
    /// [`MasterView::epoch`].
    epoch: u32,
    /// What unmuting at 0 brings back.
    unmute: UnmuteLevels,
    /// The output the writes below were for.
    written_to: Option<String>,
    fold: Option<Fold>,
    /// The folds that count as through before their outputs show them.
    holds: BTreeMap<String, Fold>,
    since_fold: Option<SinceFold>,
    asked: Option<Asked>,
    /// The write last taken for undone, which may only be slow to show.
    doubted: Option<Asked>,
    /// The master at a level asked for that hadn't shown at a stop, and the
    /// others' gain at the level the output showed then.
    unread: Option<(Master, f64)>,
    /// AudioSync's writes to the output heard, where events carry no tag.
    echo: Mirror,
    /// Its writes to the stand-in in the last [`LATE_WRITE`]: a stop's own
    /// read carries no tag.
    sent: Vec<(DeviceVolume, Duration)>,
    /// When the stand-in last got its own level back, which may show only in
    /// the next session.
    given_back: Option<Duration>,
    /// The jack or port the output heard plays through.
    port: Option<String>,
    before_swap: Option<BeforeSwap>,
    port_swapped: Option<PortSwapped>,
    /// Nothing streams and the level shown is the call's on a headset, so its
    /// stereo sink's return is an arrival and no move of the user's (S512).
    rests_in_call: bool,
    /// Keeps a fold on disk at once, so an app killed before the next save
    /// doesn't fold again (S502).
    pub(super) fold_saver: Option<FoldSaver>,
    /// The folds the presets haven't taken yet (S516).
    pub(super) row_folds: Vec<RowFold>,
    /// The outputs that go down with the others in their own volume (S525).
    following: BTreeMap<String, Following>,
    /// The levels a start was setting outputs that were left before their
    /// fold showed, by where each last stood: what a stop gives them (S527).
    homes: BTreeMap<String, (f64, f64)>,
}

impl Default for SystemMaster {
    fn default() -> Self {
        SystemMaster {
            stored: Some(StoredMaster::default()),
            in_app: audiosync_core::volume::DEFAULT_MASTER_POSITION,
            live: None,
            fold_waits: None,
            checked: None,
            renews: false,
            turned: None,
            notice: None,
            old_number: 0.0,
            told: None,
            epoch: 0,
            unmute: UnmuteLevels::default(),
            written_to: None,
            fold: None,
            holds: BTreeMap::new(),
            since_fold: None,
            stopped_on: None,
            asked: None,
            doubted: None,
            unread: None,
            echo: Mirror::default(),
            sent: Vec::new(),
            given_back: None,
            port: None,
            before_swap: None,
            port_swapped: None,
            rests_in_call: false,
            fold_saver: None,
            row_folds: Vec::new(),
            following: BTreeMap::new(),
            homes: BTreeMap::new(),
        }
    }
}

impl SystemMaster {
    /// The outputs whose own volume the master follows.
    pub(super) fn follows(&self, id: &str) -> bool {
        self.live.as_ref().is_some_and(|live| {
            live.heard.output == id || live.heard.stand_in.as_deref() == Some(id)
        })
    }

    pub(super) fn stand_in(&self) -> Option<&str> {
        self.live.as_ref()?.heard.stand_in.as_deref()
    }

    /// Whether output `id`'s own volume is the master (S493).
    pub(super) fn drives(&self, id: &str) -> bool {
        self.live.as_ref().is_some_and(|live| {
            live.heard.output == id && live.master.model == MasterModel::SystemVolume
        })
    }

    /// Whether the last arrival was of a running stream.
    pub(super) fn streams(&self) -> bool {
        self.live.as_ref().is_some_and(|live| live.heard.streaming)
    }

    /// Whether the last arrival was of a computer no speaker plays for.
    pub(super) fn rests(&self) -> bool {
        !self.streams() && self.fold_waits.is_none()
    }

    /// The level `wait` counts from with `heard` found at `found`: another
    /// default output is as far down as the last one was turned (S502), and
    /// so is a headset with its call's level, no move of the user's (S512).
    fn wait_goes_on(&self, wait: Wait, heard: &Heard, found: &MasterReading) -> Level {
        let in_call = found.hands_free || self.rests_in_call;
        match &self.live {
            Some(live) if live.heard.output != heard.output || in_call => Level {
                db: found.level.db - turned_down(wait.began, live.master.level),
                ..found.level
            },
            _ => wait.began,
        }
    }

    pub(super) fn check_soon(&mut self) {
        self.checked = None;
    }

    pub(super) fn stored(&self) -> Option<StoredMaster> {
        self.stored.clone().map(|stored| StoredMaster {
            unmute: self.unmute.clone(),
            ..stored
        })
    }

    pub(super) fn restore(&mut self, mut stored: Option<StoredMaster>) {
        if let Some(stored) = &mut stored {
            self.keeps_followers(stored);
        }
        self.unmute = stored
            .as_ref()
            .map(|stored| stored.unmute.clone())
            .unwrap_or_default();
        let last = std::mem::replace(&mut self.stored, stored);
        if self.turned.is_some()
            && let (Some(last), Some(stored)) = (last, &mut self.stored)
        {
            stored.keep(stored.saved().no_louder_than(last.saved()));
        }
        self.unread = None;
        self.renews = self.live.is_some();
        self.check_soon();
    }

    /// Output `from` is listed under the new ID `to` (S384): its fold and its
    /// unmute levels follow it. Its place as the last default output doesn't,
    /// since the new port's level isn't the user's (S506).
    pub(super) fn moved(&mut self, from: &str, to: &str) {
        if let Some(stored) = &mut self.stored
            && stored.folded.remove(from)
        {
            stored.folded.insert(to.to_owned());
        }
        let port = format!("{from}/");
        let keys: Vec<String> = self
            .unmute
            .outputs
            .keys()
            .filter(|key| *key == from || key.starts_with(&port))
            .cloned()
            .collect();
        for key in keys {
            if let Some(level) = self.unmute.outputs.remove(&key) {
                let rest = &key[from.len()..];
                self.unmute.outputs.insert(format!("{to}{rest}"), level);
            }
        }
    }

    fn kept(&self) -> SavedMaster {
        self.stored.clone().unwrap_or_default().saved()
    }

    /// What is kept when `live`'s output or jack goes: muted or at 0, it
    /// leaves the others silent until the user's next move (S506).
    fn left(&self, live: &Live) -> SavedMaster {
        let mut kept = self.kept();
        kept.silent |= live.is_silent();
        kept
    }

    /// Output `heard` takes over from the last one, or the last one goes or
    /// comes back.
    fn leaves(&mut self, heard: &Heard) {
        let goes = |live: &&Live| {
            live.is_silent()
                && (live.heard.output != heard.output || live.heard.listed != heard.listed)
        };
        if self.live.as_ref().filter(goes).is_some() {
            self.holds_the_others();
            if let Some(live) = &mut self.live {
                live.master.held = true;
            }
            self.note_rest();
        }
    }

    /// The level of the output of the last session, at rest: a start that
    /// finds it there keeps the others silent, and one that doesn't had a
    /// move in between (S506). A move on a muted output stays to be found.
    fn note_rest(&mut self) {
        let Some(live) = self.live.as_ref().filter(|live| !live.heard.streaming) else {
            return;
        };
        if !self.renews
            && !self.rests_in_call
            && live.master.model == MasterModel::SystemVolume
            && let Some(stored) = &mut self.stored
            && stored.output.as_ref() == Some(&live.heard.output)
            && (!stored.silent || live.master.held || !live.is_silent())
        {
            stored.position = live.master.level.position;
            stored.db = live
                .master
                .level
                .db
                .is_finite()
                .then_some(live.master.level.db);
            stored.fold_unread = false;
        }
    }

    /// A session stops where the output doesn't show the level asked for last:
    /// the quieter of it and the one it reads is the one to keep g from (S506).
    /// A 0 read last may be an older write's, so there the level `unshown`
    /// before it counts.
    fn stops(&mut self, unshown: Option<Asked>) {
        let Some(live) = self.live.as_ref().filter(|live| live.heard.streaming) else {
            return;
        };
        let asked = if live.master.level.position == 0.0 {
            unshown
        } else {
            self.asked.filter(|_| live.late)
        };
        if let Some(Asked { position, .. }) = asked
            && let Some(stored) = &self.stored
        {
            // S71's curve stands in for the output's, which gives no dB for a
            // level it doesn't show (S499).
            let level = Level {
                position,
                db: position_db(position * 100.0),
            };
            let master = Master {
                level,
                ..live.master
            };
            // At 0 it reads no level the others had.
            let last = stored.saved();
            let read = live.master.saved(last).gain_db;
            let read = if read.is_finite() { read } else { last.gain_db };
            self.unread = Some((master, read));
            self.stopped_at(level);
        }
    }

    /// A quit keeps the level asked for last as a stop does, but has no time
    /// for another read, which can take seconds.
    pub(super) fn quits(&mut self) {
        self.stops(self.asked.filter(|asked| !asked.shown));
    }

    /// g comes from what the output reads at the level a stop left on its way.
    fn shows_unread(&mut self, output: &str, level: Level) {
        let own = |stored: &StoredMaster| stored.output.as_deref() == Some(output);
        let at =
            |(master, _): &(Master, f64)| (master.level.position - level.position).abs() <= ROUNDED;
        if self.stored.as_ref().is_some_and(own) && self.unread.as_ref().is_some_and(at) {
            self.stopped_at(level);
            self.unread = None;
        }
    }

    fn stopped_at(&mut self, level: Level) {
        if let Some((master, read)) = self.unread
            && let Some(stored) = &mut self.stored
        {
            let gain_db = Master { level, ..master }.saved(stored.saved()).gain_db;
            stored.gain_db = Some(quieter(read, gain_db)).filter(|gain| gain.is_finite());
        }
    }

    /// A session starts on an output moved at rest while it was muted: the
    /// move ended the wait there, and the mute is what silences the others.
    fn starts_on(&mut self, heard: &Heard) {
        let moved = |live: &&Live| {
            let Master { model, held, .. } = live.master;
            let rests = !live.heard.streaming && live.heard.output == heard.output;
            rests && model == MasterModel::SystemVolume && !held
        };
        if self.live.as_ref().filter(moved).is_some()
            && let Some(stored) = &mut self.stored
        {
            stored.silent = false;
        }
    }

    fn holds_the_others(&mut self) {
        if let Some(stored) = &mut self.stored
            && stored.output.is_some()
        {
            stored.silent = true;
        }
    }

    /// Keeps the level for unmuting at 0, where the master is the system's.
    fn note_level(&mut self) {
        if self.rests_in_call {
            return;
        }
        let Some(live) = &self.live else {
            return;
        };
        let level = live.master.level.position * 100.0;
        if live.master.model != MasterModel::InAppMaster && system_unmute_keeps(level, false) {
            let key = unmute_key(&live.heard.output, self.port.as_deref());
            self.unmute.outputs.insert(key, level);
            self.unmute.last = Some(level);
        }
    }

    /// Whether the output at `position` still has to show the level last
    /// asked of it.
    fn awaits_other_than(&self, position: f64) -> bool {
        self.asked
            .is_some_and(|asked| (asked.position - position).abs() > ROUNDED)
    }

    /// The level its user just asked of the output, where it doesn't show yet
    /// and is quieter than the fold's `lower` (S502).
    fn quieter_asked(&self, arrival: &Arrival, lower: Lower) -> Option<Level> {
        let Lower::To(target_db) = lower else {
            return None;
        };
        let asked = self.asked.filter(|asked| !asked.shown)?;
        let found = arrival.found;
        // The level found tells how the card's curve lies to S71's (S499).
        let bend = found.db / position_db(found.position * 100.0);
        let bend = if bend.is_finite() && bend > 0.0 {
            bend
        } else {
            1.0
        };
        let by = bend * (position_db(asked.position * 100.0) - position_db(found.position * 100.0));
        let level = Level {
            position: asked.position,
            db: found.db + by,
        };
        (level.db < target_db).then_some(level)
    }

    /// The highest position since the last fold, where `level` is above it:
    /// of a write from before the fold, which the offset doesn't fit.
    fn passed_top(&self, level: Level) -> Option<f64> {
        let since = self.since_fold?;
        let older = level.position > since.top + ROUNDED;
        let found = |fold: Fold| fold.arrival.found == level;
        (older && !self.fold.is_some_and(found)).then_some(since.top)
    }

    /// AudioSync itself moves the slider from `before` to `now`.
    fn renumbers(&mut self, before: f64, now: f64) {
        if (now - before).abs() > POSITION_SLACK {
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

    /// Nothing written to the output heard is on its way any more.
    fn forgets_writes(&mut self) {
        self.written_to = None;
        self.fold = None;
        self.since_fold = None;
        self.asked = None;
        self.doubted = None;
        self.echo = Mirror::default();
        self.before_swap = None;
        self.port_swapped = None;
    }

    fn moves_since_fold(&mut self, position: f64) {
        if let Some(since) = &mut self.since_fold {
            since.top = since.top.max(position);
        }
    }

    /// `master` at what AudioSync last asked of the output, while that may
    /// still show.
    fn asked_for(&self, mut master: Master) -> Master {
        if let Some(asked) = self.asked
            && master.model == MasterModel::SystemVolume
        {
            master.level.position = asked.position;
            master.muted = asked.muted;
        }
        master
    }
}

/// The mirror's start as the default output moves.
pub(super) struct Starting<'a, D: Driver>(pub(super) &'a mut Controller<D>);

impl<D: Driver> MirrorStart for Starting<'_, D> {
    fn found(&mut self, silent: &str) -> Option<StandInVolume> {
        self.0
            .driver
            .endpoint_volume(silent)
            .ok()
            .map(|volume| StandInVolume {
                level: f64::from(volume.level),
                muted: volume.muted,
            })
    }

    /// Sends each call to the output it plays on: one that followed the
    /// default onto the silent endpoint would be captured there (S486).
    fn before_move(&mut self, record: &Record) {
        self.0.default_switch = DefaultSwitch::moved_by(record);
        self.0.sync_call_listeners();
        self.0.default_switch = DefaultSwitch::default();
    }

    fn after_move(&mut self, record: &Record) {
        self.0
            .master_arrives(record.console.clone(), Some(record.silent.clone()), true);
    }

    fn before_return(&mut self, speaker: &str) {
        self.0.stop_copy_on(speaker);
    }
}

impl<D: Driver> Controller<D> {
    /// The default output the user hears, and the stand-in in its place.
    pub(super) fn heard_output(&mut self) -> Option<(String, Option<String>)> {
        if let Some((speaker, silent)) = self.default_switch.pair() {
            return Some((speaker.to_owned(), Some(silent.to_owned())));
        }
        // Right after the default moved, the listing still has the old one.
        let moved = self
            .default_output
            .as_mut()
            .and_then(|(endpoints, _)| endpoints.default_id(Role::Console).ok().flatten());
        moved
            .or_else(|| {
                self.present
                    .iter()
                    .find(|endpoint| endpoint.is_default)
                    .map(|endpoint| endpoint.id.clone())
            })
            .map(|id| (id, None))
    }

    /// Follows the default output: an arrival when it, its stand-in or the
    /// streaming changed. Runs at each of those and every
    /// [`ROUTING_INTERVAL`].
    pub(super) fn sync_master(&mut self, streaming: bool) {
        if self.leaves_system_outputs {
            return;
        }
        let changed = self.system_master.live.is_none() || self.system_master.rests() == streaming;
        let due = self
            .system_master
            .checked
            .is_none_or(|at| at.elapsed() >= ROUTING_INTERVAL);
        if !changed && !due {
            return;
        }
        self.system_master.checked = Some(Instant::now());
        let Some((output, stand_in)) = self.heard_output() else {
            return;
        };
        // A new default the listing doesn't have yet waits for it.
        if stand_in.is_none() && !self.present.iter().any(|endpoint| endpoint.id == output) {
            self.system_master.check_soon();
            return;
        }
        self.master_arrives(output, stand_in, streaming);
    }

    fn master_arrives(&mut self, output: String, stand_in: Option<String>, streaming: bool) {
        let mut heard = Heard {
            listed: self.present.iter().any(|endpoint| endpoint.id == output),
            output,
            stand_in,
            streaming,
        };
        let renews = std::mem::take(&mut self.system_master.renews);
        let waited = self.system_master.fold_waits.take();
        let shown = self.shown_master();
        let live = self.system_master.live.as_ref();
        let fell = |(wait, live): (Wait, &Live)| turned_down(wait.began, live.master.level);
        let fell_db = waited.zip(live).map_or(0.0, fell);
        if !renews
            && waited.is_none()
            && self
                .system_master
                .live
                .as_ref()
                .is_some_and(|live| live.heard == heard)
        {
            self.write_owed();
            return;
        }
        if !streaming && !renews {
            self.system_master.stops(None);
        } else {
            self.read_unread();
        }
        let before = self.system_master.live.as_ref().map(|live| &live.heard);
        let another = before
            .is_some_and(|before| (&before.output, before.listed) != (&heard.output, heard.listed));
        if another {
            // Another output has an offset of its own, at the same number too.
            self.system_master.epoch = self.system_master.epoch.wrapping_add(1);
        }
        let leaving = streaming
            .then(|| self.last_masters_level(&heard.output))
            .flatten();
        self.leave_written_output(&heard.output);
        let hold = self.system_master.holds.get(&heard.output);
        if another && heard.listed && hold.is_some_and(|fold| fold.gone.is_some()) {
            // It lost what was written to it, and the system may show another
            // level first, as with another port.
            self.system_master.forgets_writes();
            self.system_master.port_swapped = Some(PortSwapped {
                at: self.driver.awake_clock(),
                mute: false,
                moved: None,
            });
        }
        if streaming && !renews {
            self.system_master.starts_on(&heard);
        }
        self.system_master.leaves(&heard);
        self.system_master.port = self.port_of(&heard.output);
        let last = self.system_master.live.as_ref();
        // The file knows nothing of a wait that began before it was read.
        let held = renews && last.is_some_and(|live| live.master.held);
        let turned = last.is_some_and(|live| live.turned && !live.heard.streaming);
        let gain_only = renews
            && last.is_some_and(|live| {
                live.heard == heard && live.master.model != MasterModel::SystemVolume
            });
        let reading = if gain_only {
            Err(BackendError::UnsupportedFormat)
        } else {
            self.read_heard(&heard)
        };
        let state = &self.system_master;
        let began = reading.as_ref().ok().map(|reading| match waited {
            Some(wait) => state.wait_goes_on(wait, &heard, reading),
            None => reading.level,
        });
        if streaming && let Some(began) = began {
            let master = self.waiting_master(&heard.output);
            self.system_master.fold_waits = master.map(|master| Wait { master, began });
        }
        if !streaming || self.system_master.fold_waits.is_some() {
            heard.streaming = false;
            let first = (renews && !held) || self.system_master.live.is_none();
            if held {
                self.system_master.holds_the_others();
            }
            self.master_rests(heard, reading, first);
            return;
        }
        self.system_master.rests_in_call = false;
        if let Some(leaving) = leaving {
            self.plays_on_beside(leaving);
        }
        if reading.as_ref().is_ok_and(|reading| !reading.hands_free) {
            self.follower_returns(&heard.output);
        }
        let settled = reading.and_then(|reading| self.settle(&heard, reading, began));
        let mut live = match settled {
            Ok(live) => live,
            Err(error) => {
                self.log.log(|| {
                    format!(
                        "master: the volume of output {} can't be used, so the master is a gain \
                         on every speaker: {error}",
                        label(&self.names, &heard.output)
                    )
                });
                self.gain_master(heard, fell_db)
            }
        };
        live.master.held |= held;
        live.turned = turned;
        self.system_master.live = Some(live);
        self.renumbers(shown);
        self.start_mirror();
        self.master_moved();
        self.follow_device_volumes();
        self.mirror_shows();
    }

    /// The level a stop left on its way may show only once another output is
    /// the default, so its own is read again (S506).
    fn read_unread(&mut self) {
        let state = &self.system_master;
        let stored = state.stored.as_ref().filter(|_| state.unread.is_some());
        if let Some(output) = stored.and_then(|stored| stored.output.clone())
            && let Ok(reading) = self.read_master(&output, false)
        {
            self.system_master.shows_unread(&output, reading.level);
        }
        self.system_master.unread = None;
    }

    fn write_owed(&mut self) {
        let Some(mut live) = self.system_master.live.take_if(|live| live.owed) else {
            return;
        };
        let Master { level, muted, .. } = live.master;
        self.write_heard(&mut live, level.position, muted);
        self.system_master.live = Some(live);
        self.master_moved();
    }

    /// The stand-in may read as written before anything listens to it.
    fn mirror_shows(&mut self) {
        let now = self.driver.awake_clock();
        if let Some(live) = &mut self.system_master.live
            && let Some(stand_in) = &live.heard.stand_in
            && let Some(reading) = self.device_volumes.reading(stand_in)
            && live.mirror.echoes(reading, now)
        {
            live.mirror.seen(reading, false, now);
        }
    }

    /// Reads the output heard. The mirror needs the write too, so on Windows
    /// it gets the level it already has (S498).
    fn read_heard(&mut self, heard: &Heard) -> Result<MasterReading, BackendError> {
        if !heard.listed {
            return Err(BackendError::DeviceGone);
        }
        let last = self.system_master.live.as_ref();
        let same = last.filter(|live| live.heard.output == heard.output);
        let muted = same.is_some_and(|live| live.master.muted);
        let known = same.map(|live| live.master.level);
        let mut reading = self.read_master(&heard.output, muted)?;
        if let Some(known) = known
            && self.system_master.passed_top(reading.level).is_some()
        {
            reading.level = known;
        }
        if let Some((level, muted)) = self.system_master.unseen_level(&heard.output) {
            return Ok(MasterReading {
                level,
                muted,
                ..reading
            });
        }
        // Over a write that hasn't shown, the level read would undo it.
        let waits = self.system_master.asked.is_some() || self.system_master.fold.is_some();
        // A PipeWire write never answers that it was refused.
        let untagged = self.driver.level_reads_back(0.0).is_some();
        if heard.streaming && heard.stand_in.is_some() && !waits && !untagged {
            self.driver
                .set_endpoint_level(&heard.output, reading.level.position as f32)?;
            return self.read_master(&heard.output, muted);
        }
        Ok(reading)
    }

    /// Output `id`'s reading; a mute that doesn't read counts as `muted`, its
    /// last state (S499).
    fn read_master(&mut self, id: &str, muted: bool) -> Result<MasterReading, BackendError> {
        let mut reading = self.driver.master_reading(id)?;
        if !reading.mute_known {
            reading.muted = muted;
        }
        Ok(reading)
    }

    /// Output `id`'s reading, unless it is the level the system gave a headset
    /// for a call, which is no move of the user's (S512).
    fn read_move(&mut self, id: &str, muted: bool) -> Option<MasterReading> {
        let reading = self.read_master(id, muted).ok()?;
        let state = &self.system_master;
        let written = state.asked.is_some() && !state.awaits_other_than(reading.level.position);
        (!reading.hands_free || written).then_some(reading)
    }

    /// Nothing streams: the master only shows the system volume. `first`: the
    /// stored level is from before this launch.
    fn master_rests(
        &mut self,
        heard: Heard,
        reading: Result<MasterReading, BackendError>,
        first: bool,
    ) {
        let number = self.shown_master();
        // From a stop on the user sees this output's own slider again.
        if let Some(asked) = &mut self.system_master.asked {
            asked.at_rest = true;
        }
        if let Some(fold) = self.system_master.fold
            && (!fold.closed || fold.gone.is_some())
            && heard.stand_in.is_none()
            && self.system_master.asked.is_none()
            && fold.settled_on != fold.arrival.found
            && reading
                .as_ref()
                .is_ok_and(|now| now.level == fold.arrival.found)
        {
            // The slider goes back to the level found, and a move counts from there.
            let found = fold.arrival.found;
            self.settle_on(
                &heard.output,
                fold.arrival,
                Some(found),
                Some(fold.settled_on),
            );
            let state = &mut self.system_master;
            state.holds.remove(&heard.output);
            state.fold = Some(Fold {
                settled_on: found,
                ..fold
            });
        }
        let before = self.came_from(&heard.output);
        let state = &mut self.system_master;
        state.rests_in_call = reading.as_ref().is_ok_and(|reading| reading.hands_free);
        // The call's sink has a mute of its own too.
        let was_muted = |live: &Live| live.heard.output == heard.output && live.master.muted;
        let muted = state.rests_in_call && state.live.as_ref().is_some_and(was_muted);
        let unread = state
            .stored
            .as_ref()
            .is_some_and(|stored| stored.fold_unread);
        // After a kill the level of a fold isn't read back yet: it is at the
        // anchor, rounded by the device.
        let folded = |saved: SavedMaster, db: f64| {
            let off = db - saved.offset.anchor_db;
            unread && saved.position > 0.0 && off > -1.0 && off < 0.25
        };
        // Moved while AudioSync was off (S506).
        let mut moved = false;
        if first
            && !state.rests_in_call
            && let (Before::Same(saved), Ok(now)) = (before, &reading)
            && saved.moved_to(now.level)
            && !folded(saved, now.level.db)
            && now.mute_known
            && let Some(stored) = &mut state.stored
        {
            moved = true;
            stored.silent &= now.muted || now.level.position <= 0.0;
        }
        let shown = match (&heard.stand_in, &state.live, &reading) {
            (Some(_), Some(live), _) => live.master,
            (_, _, Ok(reading)) => Master {
                model: MasterModel::SystemVolume,
                level: reading.level,
                offset: Offset::default(),
                muted: reading.muted || muted,
                held: false,
            },
            _ => in_app_master(state.in_app),
        };
        let (mirror, turned) = (state.live.take())
            .map(|live| (live.mirror, live.turned))
            .unwrap_or_default();
        let master = state.asked_for(Master {
            held: !moved && state.stored.as_ref().is_some_and(|stored| stored.silent),
            ..shown
        });
        state.live = Some(Live {
            heard,
            master,
            mirror,
            still_muted: master.muted,
            late: false,
            owed: false,
            ignored: None,
            turned,
        });
        state.note_rest();
        state.sees_no_mute();
        self.renumbers(number);
        self.others_wait();
        self.follow_device_volumes();
        self.tell_master();
    }

    /// Where the output heard comes from, for the core.
    fn came_from(&self, output: &str) -> Before {
        let state = &self.system_master;
        let Some(stored) = &state.stored else {
            return Before::Update {
                master: state.in_app,
            };
        };
        let Some(last) = &stored.output else {
            return Before::FreshInstall;
        };
        let saved = stored.saved();
        if !stored.system_volume {
            return Before::Changed(SavedMaster {
                gain_db: if state.in_app > 0.0 {
                    position_db(state.in_app)
                } else {
                    saved.gain_db
                },
                silent: saved.silent || state.in_app <= 0.0,
                ..saved
            });
        }
        let another_port = stored
            .port
            .as_ref()
            .zip(state.port.as_ref())
            .is_some_and(|(before, now)| before != now);
        if last == output && !another_port {
            Before::Same(saved)
        } else {
            Before::Changed(saved)
        }
    }

    /// AudioSync's own master for the settings file (S516): where an older
    /// version may play the other speakers, once a system volume is the
    /// master.
    pub(super) fn master_for_older(&self) -> f64 {
        let state = &self.system_master;
        let follows = |stored: &&StoredMaster| stored.system_volume && stored.output.is_some();
        let Some(stored) = state.stored.as_ref().filter(follows) else {
            return state.in_app;
        };
        let Some(live) = &state.live else {
            return master_for_older(stored.saved(), in_app_master(state.in_app), false);
        };
        // A call's level at rest is no move of the user's (S512).
        let here =
            !state.rests_in_call && matches!(self.came_from(&live.heard.output), Before::Same(_));
        master_for_older(stored.saved(), live.master, here)
    }

    /// The master the others keep while `output` still plays by itself and has
    /// a row to fold, which would lower it before a speaker is heard (S502).
    fn waiting_master(&mut self, output: &str) -> Option<f64> {
        let folded = |stored: &StoredMaster| stored.folded.contains(output);
        if !self.own_output_plays || self.system_master.stored.as_ref().is_some_and(folded) {
            return None;
        }
        let master = match self.came_from(output) {
            Before::Update { master } => master,
            Before::Changed(saved) => master_for_gain(saved.gain_db),
            Before::FreshInstall | Before::Same(_) => return None,
        };
        self.row_heard(output).map(|_| master)
    }

    /// Gives the others their gain for the wait, or silence while the
    /// computer is silent.
    fn others_wait(&mut self) {
        let state = &mut self.system_master;
        if let (Some(live), Some(wait)) = (&state.live, &mut state.fold_waits) {
            let level = live.master.level;
            if wait.began.position <= 0.0 {
                wait.began = level;
            }
            let silent = live.is_silent() || live.master.held;
            let master = master_for_gain(wait.gain_db(level));
            self.set_others_master(if silent { 0.0 } else { master });
        }
    }

    /// Output `id`'s row, unless it only ever played the original sound.
    fn row_heard(&mut self, id: &str) -> Option<f64> {
        // At rest no speaker was on, so the stream held none out, but a
        // default that couldn't move just now still plays the original.
        let streams = self.system_master.streams();
        if self.default_switch.holds_out_default()
            || (streams && self.held_out().iter().any(|held| held == id))
        {
            return None;
        }
        self.own_row(id)
    }

    /// Output `id`'s row, for one AudioSync can play on in the original's
    /// place.
    fn own_row(&mut self, id: &str) -> Option<f64> {
        // One that was off at row 60 at launch has no settings, but its level is remembered.
        let played = self.local_volumes.stored.remembered.contains_key(id);
        if !played && !self.policy.has_settings(id) {
            return None;
        }
        let chosen = self.policy.enabled_ids();
        let switch = &self.default_switch;
        let plays_direct = self.default_output.as_mut().is_some_and(|(endpoints, _)| {
            endpoints
                .endpoints()
                .is_ok_and(|listed| switch.silent(&listed, &chosen).is_none())
        });
        (!plays_direct).then(|| self.policy.settings(id).volume)
    }

    /// The arrival of S502 and S506 on a readable output: the fold's one
    /// write, the row, the offset and the notice. `began`: the level a wait
    /// before it counts from.
    fn settle(
        &mut self,
        heard: &Heard,
        found: MasterReading,
        began: Option<Level>,
    ) -> Result<Live, BackendError> {
        // A headset's call level is the system's own, and a row folded into
        // it would stay full on the stereo sink (S512).
        if found.hands_free {
            return Err(BackendError::UnsupportedFormat);
        }
        let output = &heard.output;
        if let Some(live) = self.resume_fold(heard, found) {
            return Ok(live);
        }
        let arrival = Arrival {
            fell_db: began.map_or(0.0, |began| turned_down(began, found.level)),
            ..self.arrival(output, found)
        };
        let state = &mut self.system_master;
        if matches!(arrival.before, Before::Changed(_)) {
            // Another jack at the same number has an offset of its own too.
            state.epoch = state.epoch.wrapping_add(1);
        }
        let stored = state.stored.as_ref();
        state.old_number = if stored.is_some_and(|stored| stored.system_volume) {
            found.level.position * 100.0
        } else {
            state.in_app
        };
        let lower = arrival.lower();
        let untagged = self.driver.level_reads_back(0.0).is_some();
        let quieter = lower.and_then(|lower| self.system_master.quieter_asked(&arrival, lower));
        let lowered = lower.and_then(|lower| {
            if let Some(asked) = quieter {
                // Already on its way.
                return Some(if untagged { asked } else { found.level });
            }
            let written = self.driver.lower_endpoint(output, lower, found.level);
            self.log.log(|| {
                format!(
                    "master: output {} folded from {:.2} dB: {}",
                    label(&self.names, output),
                    found.level.db,
                    match &written {
                        Ok(level) => format!("now {:.2} dB", level.db),
                        Err(error) => format!("failed: {error}"),
                    }
                )
            });
            written.ok()
        });
        // The fold takes the place of a move right before it (S502).
        if let (Some(lowered), Some(asked)) = (lowered, &mut self.system_master.asked) {
            asked.position = lowered.position;
            asked.at = self.driver.awake_clock();
        }
        let mut master = self
            .settle_on(output, arrival, lowered, None)
            .ok_or(BackendError::UnsupportedFormat)?;
        // On Linux the write counts as done before it shows: the others wait for
        // the user's next move all the same, as after a write that came late (S506).
        if self.driver.level_reads_back(0.0).is_some() {
            master.held |= arrival.settle(None).is_some_and(|settled| settled.held);
        }
        // Nothing is written to it when it stops (S494, S497).
        self.local_volumes.master_takes(output);
        if let (Some(lower), Some(lowered)) = (lower, lowered) {
            self.fold_written(output, arrival, lower, lowered, quieter);
            self.save_fold(output, &arrival, lowered);
        }
        Ok(Live {
            heard: heard.clone(),
            master: self.system_master.asked_for(master),
            mirror: self.mirror_so_far(),
            still_muted: found.muted,
            late: self.system_master.awaits_other_than(master.level.position),
            owed: false,
            ignored: None,
            turned: false,
        })
    }

    /// `output` as a start takes it when it reads `found`.
    fn arrival(&mut self, output: &str, found: MasterReading) -> Arrival {
        let stored = self.system_master.stored.as_ref();
        Arrival {
            before: self.came_from(output),
            found: found.level,
            muted: found.muted,
            lowest_db: found.lowest_db,
            folded: stored.is_some_and(|stored| stored.folded.contains(output)),
            row: self.row_heard(output),
            fell_db: 0.0,
        }
    }

    /// Whether the presets lose the old master once a stream starts (S516).
    pub(super) fn start_loses_the_old_master(&mut self) -> bool {
        let Some((output, stand_in)) = self.heard_output() else {
            return false;
        };
        let heard = Heard {
            listed: self.present.iter().any(|endpoint| endpoint.id == output),
            output,
            stand_in,
            streaming: false,
        };
        let Ok(found) = self.read_heard(&heard) else {
            return false;
        };
        let arrival = self.arrival(&heard.output, found);
        !found.hands_free
            && arrival.lower() != Some(Lower::Zero)
            && arrival.loses_the_old_master(None)
    }

    /// The writes to the stand-in that may still show from the last session.
    fn mirror_so_far(&self) -> Mirror {
        let live = self.system_master.live.as_ref();
        live.map(|live| live.mirror.clone()).unwrap_or_default()
    }

    /// Waits for the fold's write unless it showed: where a write shows at
    /// once and this one didn't, `lowered` is still the level found.
    fn fold_written(
        &mut self,
        output: &str,
        arrival: Arrival,
        lower: Lower,
        lowered: Level,
        quieter: Option<Level>,
    ) {
        if lower == Lower::Zero {
            // Nobody heard the level found.
            self.system_master.unmute = UnmuteLevels::default();
        }
        let untagged = self.driver.level_reads_back(0.0).is_some();
        if !untagged && lowered != arrival.found {
            return;
        }
        let now = self.driver.awake_clock();
        let target = match (lower, quieter) {
            _ if untagged => lowered,
            (_, Some(asked)) => asked,
            (Lower::Zero, _) => in_app_master(0.0).level,
            (Lower::To(db), _) => Level {
                position: arrival.found.position,
                db,
            },
        };
        let state = &mut self.system_master;
        state.written_to = Some(output.to_owned());
        let fold = Fold {
            arrival,
            target,
            guessed: !untagged && quieter.is_some(),
            asked: quieter.is_some(),
            settled_on: lowered,
            closed: false,
            moved: None,
            at: now,
            gone: None,
            back: None,
        };
        state.fold = Some(fold);
        state.since_fold = Some(SinceFold {
            top: lowered.position,
            at: now,
        });
        if untagged {
            state.holds.insert(output.to_owned(), fold);
            let written = reading_at(target.position, arrival.muted);
            state.echo.outlast(now, LATE_FOLD);
            state.echo.wrote(written, now);
        }
    }

    /// An output that counts as folded and doesn't show it yet goes the way
    /// down as a gain, so its row at 100 is never heard at the level found.
    /// When it shows another level instead, or the write is lost, its row takes
    /// that way.
    fn hold_down(&mut self) {
        let now = self.driver.awake_clock();
        let mut gains = BTreeMap::new();
        let mut changed = Vec::new();
        for (output, mut fold) in std::mem::take(&mut self.system_master.holds) {
            let listed = self.present.iter().any(|endpoint| endpoint.id == output);
            if !listed {
                fold.gone = Some(now);
                fold.back = None;
            }
            let Fold {
                arrival, target, ..
            } = fold;
            let found = arrival.found;
            let reading = self.read_move(&output, false);
            let level = reading.map_or(found, |reading| reading.level);
            let late = fold.gone.is_some() || now.saturating_sub(fold.at) > LATE_FOLD;
            // One without a readable volume never shows it.
            let unread = listed && self.driver.master_reading(&output).is_err();
            let lost = late && (reading.is_some() || unread);
            let state = &mut self.system_master;
            let heard = state.written_to.as_ref() == Some(&output);
            let asked = heard && state.asked.is_some();
            if fold.gone.is_some() && reading.is_some() && fold.back != Some(found) && !asked {
                fold.back = Some(level);
            }
            let from = fold.counts_from();
            // Its events say what a level is that isn't the fold's.
            let followed = state.fold.is_some() && heard;
            if fold.shows(level) {
                changed.push(output);
            } else if followed || fold.returns(now) || (level == found && !lost) {
                if followed
                    && reading.is_some()
                    && let Some(kept) = &mut state.fold
                    && !kept.closed
                {
                    // One behind a stand-in is only marked once it is back.
                    kept.gone = fold.gone;
                }
                let way = 10f64.powf((target.db - from.db) / 20.0);
                changed.push(output.clone());
                gains.insert(output.clone(), way);
                state.holds.insert(output, fold);
            } else {
                let own = self.policy.settings(&output).volume;
                let row = arrival.moved_row(own, target, from);
                // Its row takes the way, so the volume it reads is its own (S529).
                if let Some(reading) = reading
                    && let Some(kept) = state.follower_mut(&output)
                {
                    kept.takes(reading.level);
                }
                state.row_folds.push(RowFold {
                    output: output.clone(),
                    arrival,
                    read_back: Some(from),
                    own: (own, row),
                });
                self.gives_row(&output, row);
                changed.push(output);
            }
        }
        // So does one that followed the others and doesn't show its last level yet (S525).
        let state = &self.system_master;
        let followed = state.asked.and_then(|asked| asked.followed);
        if let Some((output, followed)) = state.written_to.clone().zip(followed) {
            *gains.entry(output).or_insert(1.0) *= 10f64.powf(followed.cover_db / 20.0);
        }
        self.policy.hold_down(gains);
        for output in changed {
            self.apply_gain(&output);
        }
    }

    fn gives_row(&mut self, output: &str, row: f64) {
        if self.policy.settings(output).volume == row {
            return;
        }
        self.policy.set_volume(output, row);
        self.log.log(|| {
            format!(
                "master: output {} is at {row} in AudioSync now",
                label(&self.names, output)
            )
        });
    }

    /// The write is on its way, so what is saved counts it as through (S502).
    fn save_fold(&mut self, output: &str, arrival: &Arrival, lowered: Level) {
        if self.system_master.fold.is_some_and(|fold| fold.guessed) {
            return;
        }
        let Some(mut stored) = self.system_master.stored() else {
            return;
        };
        let mut row = self.policy.settings(output).volume;
        let through = self.system_master.fold.map(|fold| fold.target);
        let live = self.system_master.live.as_ref();
        let held = live.is_some_and(|live| live.master.held);
        if let Some(settled) = through.and_then(|target| arrival.settle(Some(target))) {
            stored.keep(settled.saved);
            stored.fold_unread = true;
            row = settled.row.unwrap_or(row);
        }
        stored.silent |= held;
        let now = Master {
            model: MasterModel::SystemVolume,
            level: through.unwrap_or(lowered),
            offset: Offset::default(),
            muted: arrival.muted,
            held: false,
        };
        stored.in_app = Some(master_for_older(stored.saved(), now, false));
        let Some(saver) = &mut self.system_master.fold_saver else {
            return;
        };
        let fold = RowFold {
            output: output.to_owned(),
            arrival: *arrival,
            read_back: Some(through.unwrap_or(lowered)),
            own: (row, row),
        };
        if let Err(error) = saver(&stored, row, &fold) {
            self.log
                .log(|| format!("master: the fold couldn't be saved at once: {error}"));
        }
    }

    /// A start while the last fold still waits for its write: the same
    /// arrival goes on, and nothing is written again.
    fn resume_fold(&mut self, heard: &Heard, found: MasterReading) -> Option<Live> {
        let fold = self.system_master.fold?;
        // Only just back, the system may show another level there first.
        let passes = fold.returns(self.driver.awake_clock()) && !fold.shows(found.level);
        let level = if passes || found.level == fold.arrival.found {
            fold.settled_on
        } else {
            self.system_master.fold = None;
            if fold.closed || !fold.shows(found.level) {
                return None;
            }
            found.level
        };
        let last = Some(fold.settled_on);
        let held = |live: &Live| live.master.held;
        let held = self.system_master.live.as_ref().is_some_and(held);
        let mut master = self.settle_on(&heard.output, fold.arrival, Some(level), last)?;
        master.held |= held;
        master.muted = found.muted;
        // Back at the move that closed the fold, the others keep that move.
        if fold.took(found.level) {
            master.level = found.level;
        }
        self.local_volumes.master_takes(&heard.output);
        Some(Live {
            heard: heard.clone(),
            master: self.system_master.asked_for(master),
            mirror: self.mirror_so_far(),
            still_muted: found.muted,
            late: self.system_master.awaits_other_than(master.level.position),
            owed: false,
            ignored: None,
            turned: false,
        })
    }

    /// The fold's write is on the way when the output changes or the user moves
    /// a master that was at 0 before the update, so it counts as through.
    fn close_fold(&mut self, output: &str) -> Option<Master> {
        let fold = self.system_master.fold.as_mut()?;
        // A move made now isn't lost with the plug.
        fold.gone = None;
        if std::mem::replace(&mut fold.closed, true) || fold.settled_on == fold.target {
            return None;
        }
        let last = std::mem::replace(&mut fold.settled_on, fold.target);
        let Fold {
            arrival, target, ..
        } = *fold;
        self.settle_on(output, arrival, Some(target), Some(last))
    }

    /// The folds still on their way, as they will be once the outputs show
    /// them: a save counts on that (S502), but for an unplugged output, which
    /// may have lost it.
    pub(super) fn late_folds(&self) -> Vec<RowFold> {
        let state = &self.system_master;
        let lost = state.holds.iter().filter(|(_, fold)| fold.gone.is_some());
        let lost = lost.map(|(output, fold)| (output, *fold, fold.target, fold.counts_from()));
        let waits = |fold: &Fold| {
            !fold.closed && !fold.guessed && fold.gone.is_none() && fold.settled_on != fold.target
        };
        let waiting = state.fold.filter(waits).zip(state.written_to.as_ref());
        let waiting = waiting.map(|(fold, output)| (output, fold, fold.settled_on, fold.target));
        let as_saved = |(output, fold, last, now): (&String, Fold, Level, Level)| {
            let row = self.policy.settings(output).volume;
            RowFold {
                output: output.clone(),
                arrival: fold.arrival,
                read_back: Some(now),
                own: (row, fold.arrival.moved_row(row, last, now)),
            }
        };
        lost.chain(waiting).map(as_saved).collect()
    }

    /// The one of [`Self::late_folds`] where the master is that output's volume.
    pub(super) fn late_master(&self) -> Option<RowFold> {
        let state = &self.system_master;
        let on_its_way =
            |fold: &Fold| fold.gone.is_some() || (!fold.closed && fold.settled_on != fold.target);
        state.fold.filter(on_its_way)?;
        self.late_folds()
            .into_iter()
            .find(|fold| state.written_to.as_ref() == Some(&fold.output))
    }

    /// Another output is heard: what was written to the last one is done.
    fn leave_written_output(&mut self, output: &str) {
        let Some(last) = self.system_master.written_to.clone() else {
            return;
        };
        if last == output {
            return;
        }
        self.close_fold(&last);
        self.system_master.forgets_writes();
    }

    /// Takes `arrival` with the level read back after its write, if it has
    /// one: again when a device shows the write only later, and then the row
    /// moves from where it is since the level `last`.
    fn settle_on(
        &mut self,
        output: &str,
        arrival: Arrival,
        lowered: Option<Level>,
        last: Option<Level>,
    ) -> Option<Master> {
        // One the system wouldn't give up was never heard at 100 (S470), but a
        // fold written before that goes on.
        let refused = last.is_none()
            && self.default_switch.holds_out_default()
            && self.own_row(output).is_some();
        let mut stored = self.system_master.stored.clone().unwrap_or_default();
        // Settled again, a fold neither begins nor ends the others' wait (S506).
        let waits = last.is_some().then_some(stored.silent);
        let Settled {
            offset,
            held,
            saved,
            row,
            notice,
        } = arrival.settle(lowered)?;
        let level = lowered.unwrap_or(arrival.found);
        let asked = self.system_master.asked.filter(|asked| !asked.shown);
        if let Some(since) = &mut self.system_master.since_fold {
            // A move that has yet to show is newer than the fold too.
            since.top = asked.map_or(level.position, |asked| asked.position.max(level.position));
        }
        let own = self.policy.settings(output).volume;
        let row = match last {
            Some(last) => Some(arrival.moved_row(own, last, level)),
            None => row.filter(|_| !refused),
        };
        stored.output = Some(output.to_owned());
        stored.port.clone_from(&self.system_master.port);
        stored.system_volume = true;
        if !refused {
            stored.folded.insert(output.to_owned());
        }
        let last = stored.gain_db;
        stored.keep(saved);
        if let Some(waits) = waits {
            stored.silent = waits || level.position <= 0.0;
        }
        if matches!(arrival.before, Before::Same(_))
            && self.system_master.awaits_other_than(level.position)
        {
            stored.gain_db = last;
        }
        if !stored.notice_shown {
            let before = self.system_master.old_number;
            let now = level.position * 100.0;
            let shown = match notice {
                Notice::LowerNumber if now.round() != before.round() => {
                    Some(MasterNotice::LowerNumber { before, now })
                }
                Notice::None | Notice::LowerNumber => None,
                Notice::Silent if arrival.muted => Some(MasterNotice::Muted),
                Notice::Silent => Some(MasterNotice::Zero),
            };
            stored.notice_shown = shown.is_some();
            self.system_master.notice = shown;
        }
        self.system_master.stored = Some(stored);
        let arrives = matches!(arrival.before, Before::Update { .. } | Before::Changed(_));
        if arrives && (!arrival.folded || arrival.loses_the_old_master(lowered)) {
            self.system_master.row_folds.push(RowFold {
                output: output.to_owned(),
                // Its rows in the presets wait for the fold too (S516).
                arrival: Arrival {
                    folded: refused || arrival.folded,
                    ..arrival
                },
                read_back: lowered,
                own: (own, row.unwrap_or(own)),
            });
        }
        if let Some(row) = row {
            self.gives_row(output, row);
        }
        Some(Master {
            model: MasterModel::SystemVolume,
            level,
            offset,
            muted: arrival.muted,
            held: waits.unwrap_or(held),
        })
    }

    /// S505: the master as a gain on every speaker, on the stand-in's slider
    /// or AudioSync's own. `fell_db`: how far a wait before it lowered the
    /// others (S502).
    fn gain_master(&mut self, heard: Heard, fell_db: f64) -> Live {
        let before = self.came_from(&heard.output);
        let (muted, mut zero) = self.last_silence(&heard.output);
        let mut mirror = self.mirror_so_far();
        let state = &mut self.system_master;
        let was_system = state
            .stored
            .as_ref()
            .is_some_and(|stored| stored.system_volume && stored.output.is_some());
        let mut held = false;
        if let Before::Same(saved) | Before::Changed(saved) = before {
            held = saved.silent;
            if was_system {
                zero |= saved.silent && saved.position <= 0.0;
                state.in_app = master_for_gain(saved.gain_db);
            }
        }
        if fell_db < 0.0 {
            state.in_app = master_for_gain(position_db(state.in_app) + fell_db);
        }
        // Settings read late never raise the slider the user sees.
        if let Some(live) = &state.live
            && live.heard == heard
            && live.master.model == MasterModel::StandInGain
        {
            state.in_app = state.in_app.min(live.master.level.position * 100.0);
        }
        // A computer at 0 stays there, so the next step up is a quiet one.
        let left_at_0 = |live: &Live| live.master.level.position <= 0.0;
        zero |= state.live.as_ref().is_some_and(left_at_0);
        let position = if zero { 0.0 } else { state.in_app / 100.0 };
        let mut stored = state.stored.take().unwrap_or_default();
        stored.output = Some(heard.output.clone());
        stored.port.clone_from(&state.port);
        stored.system_volume = false;
        state.stored = Some(stored);
        let stands_in = heard.stand_in.as_deref().is_some_and(|stand_in| {
            self.driver.endpoint_volume(stand_in).is_ok()
                && self.write_stand_in(&mut mirror, stand_in, position, muted)
        });
        held |= zero || (muted && !stands_in);
        let position = if held && !stands_in { 0.0 } else { position };
        Live {
            heard,
            master: Master {
                model: model(false, stands_in),
                level: Level {
                    position,
                    db: position_db(position * 100.0),
                },
                offset: Offset::default(),
                muted: muted && stands_in,
                held,
            },
            mirror,
            still_muted: false,
            late: false,
            owed: false,
            ignored: None,
            turned: false,
        }
    }

    /// Whether output `id` was last muted, and at 0: as the master had it, or
    /// as the output still reads.
    fn last_silence(&mut self, id: &str) -> (bool, bool) {
        if let Some(live) = &self.system_master.live
            && live.heard.output == id
            && live.master.model != MasterModel::InAppMaster
        {
            return (live.master.muted, live.master.level.position <= 0.0);
        }
        let Ok(now) = self.driver.master_reading(id) else {
            return (false, false);
        };
        (now.muted, now.level.position <= 0.0)
    }

    /// Puts the speaker's position and mute on the stand-in (S495).
    fn start_mirror(&mut self) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        if live.master.model == MasterModel::SystemVolume {
            self.show_on_stand_in(&mut live);
        }
        self.system_master.live = Some(live);
    }

    fn write_stand_in(
        &mut self,
        mirror: &mut Mirror,
        stand_in: &str,
        position: f64,
        muted: bool,
    ) -> bool {
        let shown = self.driver.endpoint_volume(stand_in);
        // The last move may still be on its way there.
        let written = self.write_volume(stand_in, position, muted, true);
        if written.is_ok() {
            self.note_write(mirror, device_volume(shown), position, muted);
            self.note_sent(position, muted);
        }
        written.is_ok()
    }

    fn note_sent(&mut self, position: f64, muted: bool) {
        let now = self.driver.awake_clock();
        let sent = &mut self.system_master.sent;
        sent.retain(|(_, at)| now.saturating_sub(*at) <= LATE_WRITE);
        sent.push((reading_at(position, muted), now));
    }

    /// A move of the master on the output heard: writes it and reads D(v)
    /// back.
    fn write_heard(&mut self, live: &mut Live, position: f64, muted: bool) -> bool {
        let output = live.heard.output.clone();
        // Only the mute changed, so a fold on its way keeps its level, and so
        // does a call (S512).
        let mute_only = (position - live.master.level.position).abs() <= POSITION_SLACK;
        let folds = mute_only && self.system_master.fold.is_some_and(|fold| !fold.closed);
        // While the slider still shows the level found, a move counts from
        // there, and the fold's own level only passes, but for an old master
        // of 0, which leaves no level to count from (S502).
        let from_found = |fold: Fold| {
            fold.settled_on != fold.target && fold.arrival.lower() != Some(Lower::Zero)
        };
        let gives_way = !folds && self.system_master.fold.is_some_and(from_found);
        // An unplugged output takes no move, so none ends its fold.
        let listed = self.present.iter().any(|endpoint| endpoint.id == output);
        if !folds
            && !gives_way
            && listed
            && let Some(master) = self.close_fold(&output)
        {
            let held = live.master.held;
            live.master = Master { held, ..master };
        }
        let shown = self.driver.endpoint_volume(&output);
        let in_call = shown.as_ref().is_ok_and(|shown| shown.hands_free);
        let written = if folds || (mute_only && in_call) {
            self.driver.set_endpoint_mute(&output, muted)
        } else {
            self.write_volume(&output, position, muted, false)
        };
        live.owed = written.is_err() && live.heard.stand_in.is_some();
        if written.is_err() {
            return false;
        }
        let mut echo = std::mem::take(&mut self.system_master.echo);
        self.note_write(&mut echo, device_volume(shown), position, muted);
        let at = self.driver.awake_clock();
        let state = &mut self.system_master;
        let unshown = state.asked.filter(|asked| !asked.shown);
        let followed = unshown.and_then(|asked| asked.followed);
        let followed = followed.map(|followed| Followed {
            mute_alone: false,
            ..followed
        });
        if gives_way {
            state.fold = None;
        }
        if let Some(fold) = state.fold.as_mut().filter(|fold| fold.closed) {
            fold.moved = Some(position);
        }
        state.moves_since_fold(position);
        state.echo = echo;
        state.written_to = Some(output.clone());
        state.doubted = None;
        let late = |asked: Asked| asked.follows_late || !asked.shown;
        state.asked = Some(Asked {
            position,
            muted,
            shown: false,
            follows_late: state.asked.is_some_and(late),
            at_rest: !live.heard.streaming,
            followed,
            at,
        });
        if let Some(reading) = self.read_move(&output, muted) {
            self.heard_reads(live, reading);
        }
        true
    }

    /// The output heard has `reading` now. The gains follow what it plays
    /// with, except the level a fold still waits to leave, and count one from
    /// before the fold as the highest since.
    fn heard_reads(&mut self, live: &mut Live, reading: MasterReading) {
        live.still_muted = reading.muted;
        let position = reading.level.position;
        live.late = self.system_master.awaits_other_than(position);
        if let Some(asked) = &mut self.system_master.asked {
            let shown = asked.shown;
            asked.shown |= !live.late && asked.muted == reading.muted;
            if let Some(followed) = &mut asked.followed {
                followed.db = followed.db.filter(|_| asked.shown == shown);
                followed.reads(reading.level.db);
            }
        }
        self.system_master
            .shows_unread(&live.heard.output, reading.level);
        let folding = self
            .system_master
            .fold
            .is_some_and(|fold| fold.arrival.found == reading.level);
        let followed =
            |asked: Asked| asked.followed.is_some() && (!asked.shown || asked.follows_late);
        let passes = live.late && self.system_master.asked.is_some_and(followed);
        if !folding && !passes {
            let top = self.system_master.passed_top(reading.level);
            let over = top.map_or(0.0, |top| {
                position_db(position * 100.0) - position_db(top * 100.0)
            });
            live.master.level.db = reading.level.db - over;
        }
    }

    /// Notes the readings a write of `position` and `muted` over `shown`
    /// passes, where they carry no tag: the old one until it shows, and the
    /// level with the mute an earlier write may have left.
    fn note_write(&self, echo: &mut Mirror, shown: DeviceVolume, position: f64, muted: bool) {
        let Some(level) = self.driver.level_reads_back(position as f32) else {
            return;
        };
        let now = self.driver.awake_clock();
        let written = reading_at(f64::from(level), muted);
        if shown != DeviceVolume::UNKNOWN {
            echo.still_reads(shown, now);
        }
        if echo.may_show_mute(!muted, now) {
            echo.wrote(reading_at(f64::from(level), !muted), now);
        }
        echo.wrote(written, now);
    }

    /// Writes both parts of output `id`'s own volume that differ, or `both`
    /// in any case. The level goes first, so an unmute never plays the old one.
    fn write_volume(
        &mut self,
        id: &str,
        position: f64,
        muted: bool,
        both: bool,
    ) -> Result<(), BackendError> {
        // Where a write shows only later, the reading may be older than it.
        let asked = self.system_master.asked;
        let now = match self.driver.level_reads_back(position as f32) {
            Some(_) => None,
            None if both => None,
            None => self.driver.endpoint_volume(id).ok().filter(|now| {
                let now = reading_at(f64::from(now.level), now.muted);
                asked.is_none_or(|asked| same(reading_at(asked.position, asked.muted), now))
            }),
        };
        let mut result = Ok(());
        if now.is_none_or(|now| now.level != position as f32) {
            result = self.driver.set_endpoint_level(id, position as f32);
        }
        if result.is_ok() && now.is_none_or(|now| now.muted != muted) {
            result = self.driver.set_endpoint_mute(id, muted);
        }
        if result.is_err() {
            self.log.log(|| {
                format!(
                    "master: the volume of output {} set to {:.0}%: {}",
                    label(&self.names, id),
                    position * 100.0,
                    outcome(&result)
                )
            });
        }
        result
    }

    /// The user moved or unmuted the master in AudioSync (S493, S496). `set`
    /// to a number, it moved, also where it shows that one already (S506).
    fn write_master(&mut self, position: f64, muted: bool, set: bool) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        let heard = live.heard.clone();
        let mut taken = true;
        let late = self.stand_in_late(&live);
        if let Some(stand_in) = &heard.stand_in {
            taken = self.write_stand_in(&mut live.mirror, stand_in, position, muted);
        }
        if live.master.model == MasterModel::SystemVolume {
            taken = self.write_heard(&mut live, position, muted) || (taken && live.owed);
        }
        if taken {
            live.master.held &= !set;
            live.turned |= set;
            live.move_to(position, muted);
        }
        if let Some(asked) = &mut self.system_master.asked {
            asked.follows_late |= late;
        }
        self.system_master.live = Some(live);
        self.master_moved();
    }

    /// Output `id`'s own volume changed in the system; `own` when only
    /// AudioSync's writes did it (S496).
    pub(super) fn follow_master(&mut self, id: &str, own: bool) {
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        if self.system_master.rests_in_call
            && !live.heard.streaming
            && live.heard.output == id
            && let Ok(reading) = self.read_master(id, live.still_muted)
            && !reading.hands_free
        {
            let heard = live.heard.clone();
            self.system_master.live = Some(live);
            let state = &mut self.system_master;
            state.fold_waits = state.fold_waits.map(|wait| Wait {
                began: state.wait_goes_on(wait, &heard, &reading),
                ..wait
            });
            // Asked of the call's sink, which is gone.
            state.asked = None;
            self.master_rests(heard, Ok(reading), true);
            return;
        }
        if self.follow_into(&mut live, id, own) {
            self.system_master.live = Some(live);
            self.master_moved();
        } else {
            self.system_master.live = Some(live);
        }
    }

    /// The user's last move before a stop may not have been told yet, so the
    /// level is read once more. One louder than what was asked for last and
    /// hasn't shown may be an older write's, and counts for nothing (S506).
    pub(super) fn hear_last_move(&mut self) {
        let state = &self.system_master;
        let Some(live) = state.live.as_ref().filter(|live| live.heard.streaming) else {
            return;
        };
        let id = live.heard.stand_in.as_ref().unwrap_or(&live.heard.output);
        let id = id.clone();
        let master = reading_at(live.master.level.position, live.master.muted);
        let writes = state.asked.is_some() || state.fold.is_some();
        let before = self.device_volumes.reading(&id);
        let unshown = state.asked.filter(|asked| !asked.shown);
        let late = unshown.is_some()
            || state.asked.is_some_and(|asked| asked.follows_late)
            || self.stand_in_late(live);
        let mirrored = live.heard.stand_in.is_some();
        let given_back = state.given_back.filter(|_| mirrored);
        self.read_device_volume_again(id.clone());
        let now = self.device_volumes.reading(&id);
        if now != before {
            let clock = self.driver.awake_clock();
            let late = late || given_back.is_some_and(|at| clock.saturating_sub(at) <= LATE_WRITE);
            let sent = &self.system_master.sent;
            let older = |now: DeviceVolume| {
                // A mute or an unmute shows after the level written with it.
                let waits = before.is_some_and(|before| before.muted == now.muted);
                let own = |(own, at): &(DeviceVolume, Duration)| {
                    let muted = if waits { now.muted } else { own.muted };
                    same(DeviceVolume { muted, ..*own }, now)
                        && clock.saturating_sub(*at) <= LATE_WRITE
                };
                mirrored && sent.iter().any(own)
            };
            let own = now.is_some_and(|now| {
                (writes && same(now, master)) || (late && (louder(now, master) || older(now)))
            });
            self.follow_master(&id, own);
        }
        self.system_master.stops(unshown);
    }

    /// The stand-in doesn't show the master's level yet.
    fn stand_in_late(&self, live: &Live) -> bool {
        let master = reading_at(live.master.level.position, live.master.muted);
        let stand_in = live.heard.stand_in.as_deref();
        stand_in
            .and_then(|id| self.device_volumes.reading(id))
            .is_some_and(|at| louder(at, master) || louder(master, at))
    }

    fn follow_into(&mut self, live: &mut Live, id: &str, own: bool) -> bool {
        let now = self.driver.awake_clock();
        if live.heard.stand_in.as_deref() == Some(id) {
            if !self.still_stands_in(live) {
                if !own {
                    self.log.log(|| {
                        let id = label(&self.names, id);
                        format!("master: a change of {id} isn't copied, the default has left it")
                    });
                }
                return false;
            }
            let Some(reading) = self.device_volumes.reading(id) else {
                return false;
            };
            let moved = live.mirror.seen(reading, own, now);
            live.ignored = (moved.is_none() && !own).then_some((reading, now));
            return moved.is_some_and(|moved| self.mirror_move(live, moved));
        }
        if live.heard.output != id || live.master.model != MasterModel::SystemVolume {
            return false;
        }
        let Some(reading) = self.read_move(id, live.still_muted) else {
            return false;
        };
        let mirrored = live.heard.stand_in.is_some();
        let shown = reading_at(reading.level.position, reading.muted);
        if let Some(fold) = self.system_master.fold {
            if fold.returns(now) {
                return false;
            }
            if reading.level == fold.arrival.found {
                let muted = std::mem::replace(&mut live.still_muted, reading.muted);
                if own || mirrored || reading.muted == live.master.muted {
                    return muted != reading.muted;
                }
                live.move_to(live.master.level.position, reading.muted);
                return true;
            }
            let shows = fold.shows(reading.level);
            let own = own || self.system_master.echo.echoes(shown, now);
            if own && !fold.closed && !shows {
                // An older write; the fold's is still to come.
                live.still_muted = reading.muted;
                return true;
            }
            self.system_master.fold = None;
            if !fold.closed && shows {
                return self.fold_shows(live, fold, reading);
            }
            if fold.closed && own {
                // The move that closed it counts from the fold's level.
                self.system_master.holds.remove(id);
            }
        }
        let own = own || self.system_master.echo.echoes(shown, now);
        if !own {
            if let Some(asked) = &mut self.system_master.asked {
                // Where the last level showed, all before the user's move have passed.
                asked.follows_late &= !asked.shown;
            }
            self.system_master.moves_since_fold(reading.level.position);
        }
        let leveled = live.master.level.db != reading.level.db;
        let muted = live.still_muted != reading.muted;
        self.heard_reads(live, reading);
        let shows = |asked: &mut Asked| {
            asked.muted == reading.muted
                && (asked.position - reading.level.position).abs() <= ROUNDED
                && now.saturating_sub(asked.at) <= LATE_FOLD
        };
        if let Some(asked) = self.system_master.doubted.take_if(shows) {
            live.move_to(asked.position, asked.muted);
            live.ignored = None;
            self.show_on_stand_in(live);
            return true;
        }
        if own {
            let late = self
                .system_master
                .asked
                .is_some_and(|asked| !same(reading_at(asked.position, asked.muted), shown));
            let older = self.system_master.passed_top(reading.level).is_some();
            if !mirrored && !late && !older {
                live.master.level.position = reading.level.position;
            }
            return true;
        }
        if !leveled && !muted {
            return false;
        }
        let ports = |swapped: &PortSwapped| {
            now.saturating_sub(swapped.at) <= PORT_SWAP && !(muted && swapped.mute)
        };
        self.system_master.port_swapped = self.system_master.port_swapped.filter(ports);
        if let Some(swapped) = self.system_master.port_swapped {
            self.system_master.port_swapped = Some(PortSwapped {
                mute: swapped.mute || muted,
                moved: swapped.moved.filter(|_| !leveled),
                ..swapped
            });
            if live.heard.streaming {
                let mut kept = self.system_master.left(live);
                if let Some(moved) = swapped.moved.filter(|_| leveled) {
                    kept.gain_db = quieter(moved, kept.gain_db);
                }
                return self.port_arrives(live, kept);
            }
            let state = &mut self.system_master;
            state.asked = None;
            state.renumbers(live.master.level.position, reading.level.position);
            live.master.level.position = reading.level.position;
            live.master.muted = reading.muted;
            return true;
        }
        if self.system_master.port.is_some() {
            let kept = self.system_master.left(live);
            let swap = &mut self.system_master.before_swap;
            match swap {
                // The user's move and the port's level and mute may all come
                // before the port.
                Some(first) if now.saturating_sub(first.at) <= PORT_SWAP => {
                    first.kept.silent |= kept.silent;
                    if leveled {
                        first.kept.gain_db = quieter(first.kept.gain_db, kept.gain_db);
                        first.level = true;
                    }
                }
                _ => {
                    *swap = Some(BeforeSwap {
                        kept,
                        level: leveled,
                        at: now,
                    });
                }
            }
        }
        if !mirrored {
            self.system_master.asked = None;
            live.late = false;
            live.move_to(reading.level.position, reading.muted);
        }
        true
    }

    /// Whether the default is on the stand-in of `live` still. Once it has
    /// left, the stand-in reads its own level, which is no move (S497).
    fn still_stands_in(&self, live: &Live) -> bool {
        let Heard {
            output, stand_in, ..
        } = &live.heard;
        let pair = stand_in.as_deref().map(|stand_in| (&**output, stand_in));
        self.default_switch.pair() == pair
    }

    /// The user moved the stand-in to `moved`: the speaker follows.
    fn mirror_move(&mut self, live: &mut Live, moved: DeviceVolume) -> bool {
        let DeviceVolume {
            volume: Some(position),
            muted: Some(muted),
        } = moved
        else {
            return false;
        };
        if live.master.model == MasterModel::SystemVolume {
            self.write_heard(live, position, muted);
        }
        live.move_to(position, muted);
        true
    }

    /// The output reads `reading` after the fold's write, or still does once
    /// the write had its time.
    fn fold_shows(&mut self, live: &mut Live, fold: Fold, reading: MasterReading) -> bool {
        let output = live.heard.output.clone();
        let MasterReading { level, muted, .. } = reading;
        let last = Some(fold.settled_on);
        let Some(master) = self.settle_on(&output, fold.arrival, Some(level), last) else {
            return false;
        };
        self.system_master.holds.remove(&output);
        self.system_master
            .renumbers(live.master.level.position, level.position);
        // Any level still asked is from before the fold.
        if let Some(asked) = &mut self.system_master.asked {
            asked.position = level.position;
        }
        live.master = Master {
            muted: self.system_master.asked.map_or(muted, |asked| asked.muted),
            held: live.master.held,
            ..master
        };
        live.still_muted = muted;
        live.late = self.system_master.awaits_other_than(level.position);
        if live.heard.streaming {
            live.ignored = None;
            self.show_on_stand_in(live);
        }
        true
    }

    fn show_on_stand_in(&mut self, live: &mut Live) {
        if let Some(stand_in) = live.heard.stand_in.clone() {
            let Master { level, muted, .. } = live.master;
            self.write_stand_in(&mut live.mirror, &stand_in, level.position, muted);
            // What it shows from before the fold may come as late as the fold.
            if self.system_master.since_fold.is_some() {
                live.mirror.outlast(self.driver.awake_clock(), LATE_FOLD);
            }
        }
    }

    /// What AudioSync wrote has had its time: what the volumes read now is
    /// what counts.
    pub(super) fn settle_late_writes(&mut self) {
        self.settle_followers();
        if !self.system_master.holds.is_empty() {
            self.hold_down();
        }
        let now = self.driver.awake_clock();
        let state = &mut self.system_master;
        let past = |at: Duration, limit: Duration| now.saturating_sub(at) > limit;
        if let (Some(live), Some(fold)) = (&state.live, &mut state.fold)
            && live.heard.stand_in.is_none()
            && fold.settled_on == fold.target
            && !self
                .present
                .iter()
                .any(|endpoint| endpoint.id == live.heard.output)
        {
            fold.gone = Some(now);
            // What was asked before the fold is lost with it.
            state.since_fold = None;
        }
        let asked = state.asked.is_some_and(|asked| past(asked.at, LATE_WRITE));
        let waits = state.fold.is_some_and(|fold| fold.returns(now));
        let fold = state
            .fold
            .filter(|fold| past(fold.at, LATE_WRITE) && !waits);
        if state.fold.is_some_and(|fold| past(fold.at, LATE_FOLD)) && !waits {
            state.fold = None;
        }
        let since_fold = state.since_fold.take_if(|since| past(since.at, LATE_FOLD));
        let live = state.live.as_ref();
        let ignored = live.and_then(|live| live.ignored);
        // With nothing asked of the output, no later check would copy it.
        let ignored = state.asked.is_none() && ignored.is_some_and(|(_, at)| past(at, LATE_WRITE));
        if !asked && fold.is_none() && !ignored && since_fold.is_none() {
            return;
        }
        let Some(mut live) = state.live.take() else {
            return;
        };
        let written = state.asked.take_if(|_| asked);
        let lost = written.filter(|asked| !asked.shown);
        if let Some(followed) = lost.and_then(|asked| asked.followed) {
            let kept = self.system_master.left(&live);
            self.port_arrives(&mut live, kept);
            let output = live.heard.output.clone();
            let reads_db = live.master.level.db;
            let left_db = followed
                .db
                .map_or(0.0, |db| follower_gain_db(db, reads_db, None));
            self.system_master.live = Some(live);
            self.row_takes(&output, left_db);
            self.master_moved();
            return;
        }
        let at_rest = written.is_some_and(|asked| asked.at_rest);
        if (asked || fold.is_some() || since_fold.is_some())
            && live.master.model == MasterModel::SystemVolume
            && let Some(reading) = self.read_move(&live.heard.output, live.still_muted)
        {
            let state = &mut self.system_master;
            let waits = state.fold.is_some_and(|fold| {
                !fold.closed && fold.arrival.found != reading.level && !fold.shows(reading.level)
            });
            let shown = reading_at(reading.level.position, reading.muted);
            // Until the fold shows, any level asked before it is still to give way.
            let older = state.passed_top(reading.level).is_some()
                || (waits && state.echo.echoes(shown, now));
            // Back at the move that closed the fold, the output took both.
            let took = fold.is_some_and(|fold| fold.took(reading.level));
            if took {
                state.fold = None;
                state.holds.remove(&live.heard.output);
            }
            match fold {
                Some(mut fold)
                    if !older
                        && fold.settled_on != reading.level
                        && (!fold.closed
                            || fold.arrival.found == reading.level
                            || (fold.gone.is_some() && !took)) =>
                {
                    self.fold_shows(&mut live, fold, reading);
                    fold.settled_on = reading.level;
                    // An older level that is lower: the fold's is still to come,
                    // unless it was lost with the plug.
                    let waits = !fold.closed && !fold.shows(reading.level) && fold.gone.is_none();
                    self.system_master.fold = waits.then_some(fold);
                }
                _ if older => {}
                // Still at a level from before the fold: the slider goes there and nobody else.
                _ if live.heard.streaming
                    && since_fold
                        .is_some_and(|since| reading.level.position > since.top + ROUNDED) =>
                {
                    let before = live.master.saved(self.system_master.kept());
                    let (from, level) = (live.master.level.position, reading.level);
                    self.system_master.renumbers(from, level.position);
                    live.master = Master {
                        level,
                        offset: Offset {
                            k_db: before.gain_db - level.db,
                            anchor_db: level.db,
                        },
                        muted: reading.muted,
                        held: before.silent,
                        ..live.master
                    };
                    live.still_muted = reading.muted;
                    live.ignored = None;
                    self.show_on_stand_in(&mut live);
                }
                _ if !asked && fold.is_none() => {}
                _ => {
                    self.heard_reads(&mut live, reading);
                    let off = reading.level.position - live.master.level.position;
                    if live.heard.stand_in.is_none() {
                        live.master.level.position = reading.level.position;
                        live.master.muted = reading.muted;
                    } else if at_rest
                        && (off.abs() > ROUNDED || (live.master.muted && !reading.muted))
                    {
                        // Set back by the user before the start.
                        live.move_to(reading.level.position, reading.muted);
                        live.ignored = None;
                        self.system_master.doubted = written;
                        self.show_on_stand_in(&mut live);
                    } else if reading.muted && !live.master.muted {
                        // The user's mute, which read like AudioSync's write.
                        live.master.muted = true;
                        live.ignored = None;
                        self.system_master.doubted = written;
                        self.show_on_stand_in(&mut live);
                    }
                }
            }
        }
        // The level set right before a fold may still show, and its mute after it.
        if let Some(fold) = self.system_master.fold
            && fold.asked
            && !fold.closed
            && let Some(written) = written
        {
            self.system_master.doubted = Some(Asked {
                position: fold.target.position,
                ..written
            });
        }
        let shown = reading_at(live.master.level.position, live.master.muted);
        if let Some((ignored, _)) = live.ignored.take_if(|_| asked || fold.is_some() || ignored)
            && !same(ignored, shown)
            && let Some(stand_in) = &live.heard.stand_in
            && self.still_stands_in(&live)
            && self.device_volumes.reading(stand_in) == Some(ignored)
        {
            let folded = self.system_master.since_fold.or(since_fold).is_some();
            if folded && louder(ignored, shown) {
                // From before the fold, and no move of the user's (S496).
                self.show_on_stand_in(&mut live);
            } else {
                self.mirror_move(&mut live, ignored);
            }
        }
        self.system_master.live = Some(live);
        self.master_moved();
    }

    /// The jack or port output `id` plays through, where the system says.
    fn port_of(&self, id: &str) -> Option<String> {
        let endpoint = self.present.iter().find(|endpoint| endpoint.id == id)?;
        self.driver.output_port(endpoint)
    }

    /// Looks whether the output heard changed its jack or port. The system
    /// keeps a volume for each, so that is another output's arrival and no
    /// move of the user's (S506).
    pub(super) fn follow_port(&mut self) {
        let Some(live) = &self.system_master.live else {
            return;
        };
        let port = self.port_of(&live.heard.output);
        if port.is_none() || port == self.system_master.port {
            return;
        }
        let known = std::mem::replace(&mut self.system_master.port, port).is_some();
        if !known
            && live.heard.streaming
            && let Some(stored) = self.system_master.stored.as_mut()
        {
            stored.port.clone_from(&self.system_master.port);
        }
        let Some(mut live) = self.system_master.live.take() else {
            return;
        };
        let mut arrived = false;
        let mut renumbered = false;
        if known && live.master.model == MasterModel::SystemVolume {
            self.system_master.holds.remove(&live.heard.output);
            let now = self.driver.awake_clock();
            let reads = self.driver.master_reading(&live.heard.output);
            let came = reads.is_ok_and(|reads| reads.level.db != live.master.level.db);
            let mut kept = self.system_master.left(&live);
            let mut swapped = PortSwapped {
                at: now,
                mute: false,
                moved: None,
            };
            let before = self.system_master.before_swap.take();
            if let Some(before) = before
                && now.saturating_sub(before.at) <= PORT_SWAP
            {
                swapped.mute = before.kept.silent && !live.is_silent();
                kept.silent |= before.kept.silent;
                if before.level {
                    renumbered = true;
                    swapped.moved = (!came).then_some(kept.gain_db);
                    kept.gain_db = if came {
                        quieter(before.kept.gain_db, kept.gain_db)
                    } else {
                        before.kept.gain_db
                    };
                }
            }
            self.system_master.port_swapped = Some(swapped);
            if live.heard.streaming {
                arrived = self.port_arrives(&mut live, kept);
            } else if kept.silent {
                let state = &mut self.system_master;
                state.holds_the_others();
                // Before the first session nobody waits.
                live.master.held = state.fold_waits.is_some() || state.kept().silent;
            }
        }
        self.system_master.live = Some(live);
        if arrived {
            self.master_moved();
        } else if renumbered {
            // The port's volume came first, as a move of the user's.
            self.system_master.epoch = self.system_master.epoch.wrapping_add(1);
            self.tell_master();
        }
    }

    /// The output heard plays through another port, whose own volume stands:
    /// the others keep the gain in `kept`, and nothing is written to it.
    fn port_arrives(&mut self, live: &mut Live, kept: SavedMaster) -> bool {
        let output = live.heard.output.clone();
        let Some(reading) = self.read_move(&output, live.still_muted) else {
            return false;
        };
        let state = &mut self.system_master;
        state.fold = None;
        let asked = state.asked.take();
        state.echo = Mirror::default();
        let arrival = Arrival {
            before: Before::Changed(kept),
            found: reading.level,
            // The jack's own mute counts, and one AudioSync asked for lands on it.
            muted: reading.muted || asked.is_some_and(|asked| asked.muted && !asked.shown),
            lowest_db: reading.lowest_db,
            folded: true,
            row: None,
            fell_db: 0.0,
        };
        let Some(master) = self.settle_on(&output, arrival, None, None) else {
            return false;
        };
        // Its volume may have shown before the port did.
        self.system_master.epoch = self.system_master.epoch.wrapping_add(1);
        live.master = master;
        live.still_muted = reading.muted;
        live.late = false;
        self.show_on_stand_in(live);
        true
    }

    /// The master stands somewhere new: what is kept, every gain, and the
    /// windows.
    fn master_moved(&mut self) {
        let state = &mut self.system_master;
        state.note_rest();
        state.sees_no_mute();
        let Some(live) = &state.live else {
            return;
        };
        let master = live.master;
        if master.model != MasterModel::SystemVolume {
            state.in_app = master.level.position * 100.0;
        }
        // A raise from 0 that hasn't shown has no level to keep yet.
        let known = master.level.position <= 0.0 || master.level.db.is_finite();
        if live.heard.streaming
            && known
            && !state.renews
            && let Some(stored) = state.stored.as_mut()
        {
            let last = stored.gain_db;
            stored.keep(master.saved(stored.saved()));
            // Nor has a level the user may have left on the stand-in already.
            let left =
                |(ignored, _)| !same(ignored, reading_at(master.level.position, master.muted));
            if live.ignored.is_some_and(left) {
                stored.gain_db = last;
            } else if live.late {
                stored.gain_db = last.map(|last| quieter(last, stored.gain_db.unwrap_or(last)));
            }
            if live.turned {
                state.turned = stored.gain_db;
            }
        }
        // A move while nothing streams ends the wait too, once the output is
        // unmuted (S506).
        if !live.heard.streaming
            && !master.held
            && !master.muted
            && master.level.position > 0.0
            && let Some(stored) = state.stored.as_mut()
            && stored.gain_db.is_some()
        {
            stored.silent = false;
        }
        if live.heard.streaming {
            let output = live.heard.output.clone();
            let gains = Master {
                muted: master.muted || (state.asked.is_some() && live.still_muted),
                ..master
            }
            .gains();
            let default_output = if state.mute_is_due() {
                0.0
            } else {
                gains.default_output
            };
            // The slider position with that gain on S71's curve.
            let position = |gain: f64| 100.0 * gain.cbrt();
            self.policy
                .set_driven(Some((output, position(default_output))));
            self.hold_down();
            self.set_others_master(position(gains.others));
        }
        self.others_wait();
        let silence = self.system_master_view().silence;
        let gone = match self.system_master.notice {
            Some(MasterNotice::Muted) => silence != MasterSilence::Muted,
            Some(MasterNotice::Zero) => silence != MasterSilence::Zero,
            _ => false,
        };
        if gone {
            self.system_master.notice = None;
        }
        self.tell_master();
    }

    /// Tells the windows when what they show of the master changed.
    fn tell_master(&mut self) {
        self.system_master.note_level();
        let shown = Some((self.shown_master(), self.system_master_view()));
        if self.system_master.told != shown {
            self.system_master.told = shown;
            self.pending.push(BackendEvent::MasterChanged);
        }
    }

    /// Puts back the stand-in's own volume once the default has left it
    /// (S497).
    pub(super) fn put_back_stand_in(&mut self) {
        let Some((id, found)) = self.default_switch.take_owed() else {
            return;
        };
        let shown = self.driver.endpoint_volume(&id);
        let written = self.write_volume(&id, found.level, found.muted, false);
        if written.is_ok() {
            self.note_sent(found.level, found.muted);
            self.system_master.given_back = Some(self.driver.awake_clock());
            if let Some(mut live) = self.system_master.live.take() {
                let shown = device_volume(shown);
                self.note_write(&mut live.mirror, shown, found.level, found.muted);
                self.system_master.live = Some(live);
            }
        }
        self.log.log(|| {
            format!(
                "master: the volume of {} put back to {:.0}%: {}",
                label(&self.names, &id),
                found.level * 100.0,
                outcome(&written)
            )
        });
        self.system_master.check_soon();
    }

    /// AudioSync itself has moved the slider from `number`.
    fn renumbers(&mut self, number: f64) {
        let now = self.shown_master();
        self.system_master.renumbers(number / 100.0, now / 100.0);
    }

    /// The master slider's position, 0 to 100.
    pub(super) fn shown_master(&self) -> f64 {
        match &self.system_master.live {
            Some(live) if live.master.model != MasterModel::InAppMaster => {
                live.master.level.position * 100.0
            }
            _ => self.system_master.in_app,
        }
    }

    pub(super) fn move_master(&mut self, position: f64) {
        match &mut self.system_master.live {
            Some(live) if live.master.model != MasterModel::InAppMaster => {
                self.write_master(position / 100.0, false, true);
            }
            Some(live) => {
                live.move_to(position / 100.0, false);
                self.system_master.in_app = position;
                if self
                    .system_master
                    .live
                    .as_ref()
                    .is_some_and(|live| live.heard.streaming)
                {
                    self.master_moved();
                } else {
                    if position > 0.0
                        && let Some(stored) = &mut self.system_master.stored
                    {
                        stored.silent = false;
                    }
                    self.set_others_master(position);
                }
            }
            None => {
                self.system_master.in_app = position;
                self.set_others_master(position);
            }
        }
    }

    /// The in-app master as saved, no move of the user's: a running stream
    /// takes it at the next check, where it is the master (S505).
    pub(super) fn take_in_app_master(&mut self, position: f64) {
        let turned = self.system_master.turned.take();
        let position = turned.map_or(position, |gain| position.min(master_for_gain(gain)));
        self.system_master.in_app = position;
        let takes =
            |live: &Live| live.master.model == MasterModel::InAppMaster && !live.heard.streaming;
        if self.system_master.live.as_ref().is_none_or(takes) {
            self.set_others_master(position);
        }
    }

    /// The row of a speaker switched on for the first time (S503): as loud as
    /// row 60 with no gain on top.
    pub(super) fn give_first_row(&mut self, id: &str, network: bool) {
        let Some(live) = &self.system_master.live else {
            return;
        };
        if live.master.model != MasterModel::SystemVolume || self.system_master.drives(id) {
            return;
        }
        // At 0 and in a call (S512) the last gain the others were heard with
        // counts (S506).
        let last = self
            .system_master
            .stored
            .clone()
            .unwrap_or_default()
            .saved();
        let gain = match self.system_master.fold_waits {
            Some(wait) => wait.gain_db(live.master.level),
            None if self.system_master.rests_in_call => last.gain_db,
            None => live.master.saved(last).gain_db,
        };
        if network {
            if let Some(airplay) = self.airplay.as_mut() {
                airplay.set_volume(id, first_network_row(gain));
            }
        } else {
            self.policy.set_volume(id, first_local_row(gain));
        }
    }

    /// Mutes or unmutes the computer. The position stays, but unmuting at 0
    /// without a mute brings back a level it had.
    pub(super) fn mute_system_master(&mut self, muted: bool) {
        let state = &mut self.system_master;
        let Some(live) = &state.live else {
            return;
        };
        let (master, output) = (live.master, live.heard.output.clone());
        if muted {
            state.marks_own_mute(&output, false);
        }
        if master.model == MasterModel::InAppMaster {
            // It started at 0 after a silent output.
            if !muted && master.held {
                let level = master_for_gain(state.kept().gain_db);
                self.move_master(system_unmute_to((level > 0.0).then_some(level), None));
            }
            return;
        }
        // Under half a percent the windows show 0.
        let position = if muted || master.muted || master.level.position >= 0.005 {
            master.level.position
        } else {
            let key = unmute_key(&output, state.port.as_deref());
            let here = state.unmute.outputs.get(&key).copied();
            system_unmute_to(here, state.unmute.last) / 100.0
        };
        self.write_master(position, muted, false);
    }

    pub(super) fn system_master_view(&self) -> MasterView {
        let Some(live) = &self.system_master.live else {
            return MasterView::default();
        };
        let master = live.master;
        let system = master.model != MasterModel::InAppMaster;
        let silence = if system && master.muted {
            MasterSilence::Muted
        } else if system && master.level.position <= 0.0 {
            MasterSilence::Zero
        } else if master.held && (live.heard.streaming || !system) {
            MasterSilence::Held
        } else {
            MasterSilence::None
        };
        MasterView {
            system,
            output: (master.model == MasterModel::SystemVolume).then(|| live.heard.output.clone()),
            own: (!system).then(|| live.heard.output.clone()),
            silence,
            others_under_db: Some(position_db(self.policy.master()))
                .filter(|db| system && db.is_finite())
                .map(|db| (-db).round() as i32),
            notice: self.system_master.notice,
            epoch: self.system_master.epoch,
            followers: self.followers_own(),
        }
    }

    pub(super) fn close_master_notice(&mut self) {
        self.system_master.notice = None;
    }
}

impl Live {
    /// The computer is muted or at 0.
    fn is_silent(&self) -> bool {
        let Master { model, level, .. } = self.master;
        model != MasterModel::InAppMaster && (self.master.muted || level.position <= 0.0)
    }

    /// A move or an unmute ends the wait of the other speakers (S506).
    fn move_to(&mut self, position: f64, muted: bool) {
        let master = &mut self.master;
        let moved = position != master.level.position || (master.muted && !muted);
        master.held &= !moved;
        self.turned |= moved;
        master.level.position = position;
        master.muted = muted;
        if master.model != MasterModel::SystemVolume {
            master.level.db = position_db(position * 100.0);
        }
    }
}

impl Fold {
    /// Whether `level` is the write, rounded down by the device at most, or
    /// either way where its user asked for that level.
    fn shows(&self, level: Level) -> bool {
        let slack = if self.asked { ROUNDED } else { POSITION_SLACK };
        (self.target.position - level.position).abs() <= slack
            || (level.db <= self.target.db && level.db > self.target.db - 1.0)
    }

    /// The level its row counts from once the write is lost: never one below
    /// the level found, which the system may still restore.
    fn counts_from(&self) -> Level {
        let found = self.arrival.found;
        self.back.filter(|back| back.db > found.db).unwrap_or(found)
    }

    /// Unplugged since, its output shows the move that closed it.
    fn took(&self, level: Level) -> bool {
        let at_move = |at: f64| (level.position - at).abs() <= ROUNDED;
        self.gone.is_some() && self.moved.is_some_and(at_move)
    }

    /// Whether its output is unplugged or only just back, when the system may
    /// show another level first, as with another port.
    fn returns(&self, now: Duration) -> bool {
        let lately = |at| now.saturating_sub(at) <= PORT_SWAP;
        self.gone.is_some_and(lately)
    }
}

/// Slack for a position read back as a float32.
const POSITION_SLACK: f64 = 1e-4;

/// Half a 0.25 dB step near the top of the slider, which a device may round by.
const ROUNDED: f64 = 0.005;

fn reading_at(position: f64, muted: bool) -> DeviceVolume {
    DeviceVolume {
        volume: Some(position),
        muted: Some(muted),
    }
}

fn same(a: DeviceVolume, b: DeviceVolume) -> bool {
    a.muted == b.muted
        && a.volume
            .zip(b.volume)
            .is_some_and(|(a, b)| (a - b).abs() <= POSITION_SLACK)
}

/// Whether an output at `a` is heard louder than at `b`.
fn louder(a: DeviceVolume, b: DeviceVolume) -> bool {
    let higher = |(a, b): (f64, f64)| a > b + ROUNDED;
    (a.muted == Some(false) && b.muted == Some(true)) || a.volume.zip(b.volume).is_some_and(higher)
}

/// The system keeps a volume for each port, so each has its own level.
fn unmute_key(output: &str, port: Option<&str>) -> String {
    match port {
        Some(port) => format!("{output}/{port}"),
        None => output.to_owned(),
    }
}

fn in_app_master(position: f64) -> Master {
    Master {
        model: MasterModel::InAppMaster,
        level: Level {
            position: position / 100.0,
            db: position_db(position),
        },
        offset: Offset::default(),
        muted: false,
        held: false,
    }
}
