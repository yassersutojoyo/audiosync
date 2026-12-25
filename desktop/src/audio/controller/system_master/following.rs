//! An output that was the master's and plays on beside another default output
//! (S525 to S529): it goes down with the others in its own volume, and gets
//! its level back when it stops. The core decides how far.

use audiosync_core::policy::device_volume::DeviceVolume;
use audiosync_core::policy::system_volume::{
    Follower, LATE_WRITE, Level, MasterModel, Mirror, follower_gain_db, follower_row,
    master_for_gain, position_db,
};

use super::{
    Asked, Followed, MasterReading, POSITION_SLACK, ROUNDED, StoredMaster, SystemMaster,
    reading_at, unmute_key,
};
use crate::audio::controller::device_volume::outcome;
use crate::audio::controller::{Controller, Driver, label};
use crate::audio::system_master::StoredFollower;
use std::collections::BTreeMap;
use std::time::Duration;

/// What AudioSync last did to an output that goes down with the others.
pub(super) struct Following {
    /// Its writes, where events carry no tag.
    echo: Mirror,
    /// The level asked, in dB, and whether the output is silent with the
    /// master; none while its volume can't be written.
    asked: Option<(f64, bool)>,
    /// When, until it shows.
    sent: Option<Duration>,
    /// The level AudioSync last wrote, in dB, or the one the output kept where it refused; none
    /// while it never tried, so what the output shows is its user's (S528).
    sent_db: Option<f64>,
    /// The position and mute it had as that was written.
    sent_over: (f64, bool),
    /// An earlier write with the other mute may still show before it.
    mute_passes: bool,
    /// When the last was written over another level that hadn't shown: that
    /// one may still pass, also once the output reads like the last.
    passing: Option<Duration>,
    /// The loudest level written before it was left that may still pass, in dB.
    older_db: f64,
    reads_db: f64,
    /// What AudioSync's gain takes of the way down (S528).
    gain_db: f64,
    lacks: Option<Lacks>,
}

/// What of its own level only S71's curve tells until the output shows it
/// (S499).
#[derive(Clone, Copy, PartialEq)]
enum Lacks {
    Db,
    Place,
}

impl Following {
    fn new(reads_db: f64, gain_db: f64) -> Following {
        Following {
            echo: Mirror::default(),
            asked: None,
            sent: None,
            sent_db: None,
            sent_over: (f64::INFINITY, false),
            mute_passes: false,
            passing: None,
            older_db: f64::NEG_INFINITY,
            reads_db,
            gain_db,
            lacks: None,
        }
    }

    /// When it was last written, until nothing of that is left to show.
    fn late(&self) -> Option<Duration> {
        self.sent.or(self.passing)
    }
}

/// The output whose volume was the master, as another becomes the default.
pub(super) struct Leaving {
    output: String,
    level: Level,
    muted: bool,
    echo: Mirror,
    /// When its level was written, until it shows.
    sent: Option<Duration>,
    reads_db: f64,
    lacks: Option<Lacks>,
    /// The loudest level written to it that may still pass before this one, in dB.
    passing: Option<f64>,
    /// What it was last written, if not this level.
    written: Option<Level>,
    mute_alone: bool,
    /// The level a stop gives it instead.
    home: Option<f64>,
}

impl StoredFollower {
    fn own_db(&self) -> f64 {
        self.db.unwrap_or(f64::NEG_INFINITY)
    }

    fn level_db(&self, gain_db: f64) -> f64 {
        let follower = Follower {
            own_db: self.own_db(),
            gain_db: self.gain_db.unwrap_or(0.0),
        };
        // At 0 it is as low as it goes.
        if self.position <= 0.0 {
            follower.own_db
        } else {
            follower.level_db(gain_db)
        }
    }

    /// The position and mute a stop leaves it at.
    fn home(&self) -> (f64, bool) {
        (self.found.unwrap_or(self.position), self.muted)
    }

    pub(super) fn muted_by_audiosync(&self) -> bool {
        !self.muted && self.lowered.is_some_and(|(_, muted)| muted)
    }

    pub(super) fn takes(&mut self, level: Level) {
        self.position = level.position;
        self.db = Some(level.db).filter(|db| db.is_finite());
        self.found = None;
    }

    pub(super) fn wrote(&mut self, position: f64, muted: bool) {
        let home = self.home();
        self.lowered = Some((position, muted)).filter(|wrote| *wrote != home);
    }
}

impl SystemMaster {
    /// The level written to output `id` that its volume doesn't show yet.
    pub(super) fn unseen_level(&self, id: &str) -> Option<(Level, bool)> {
        let sent = self.following.get(id)?.late();
        let kept = self.stored.as_ref()?.followers.get(id)?;
        let (position, muted) = kept.lowered.unwrap_or(kept.home());
        let db = self.following.get(id)?.sent_db.unwrap_or(kept.own_db());
        sent.map(|_| (Level { position, db }, muted))
    }

    /// Whether the level of output `id` is stored here (S529), and so not as
    /// S472 has it.
    pub(in crate::audio::controller) fn has_follower(&self, id: &str) -> bool {
        self.follower(id).is_some()
    }

    fn follower(&self, id: &str) -> Option<StoredFollower> {
        self.stored.as_ref()?.followers.get(id).copied()
    }

    pub(super) fn follower_mut(&mut self, id: &str) -> Option<&mut StoredFollower> {
        self.stored.as_mut()?.followers.get_mut(id)
    }

    /// Whether the mute output `id` has as the default is AudioSync's (S526).
    pub(super) fn marks_own_mute(&mut self, id: &str, ours: bool) {
        if let Some(stored) = &mut self.stored {
            stored.own_mutes.remove(id);
            if ours {
                stored.own_mutes.insert(id.to_owned());
            }
        }
    }

    /// Whether output `id` has a mute of AudioSync's from when it was the
    /// default, which is told by its level from here.
    fn takes_own_mute(&mut self, id: &str) -> bool {
        let stored = self.stored.as_mut();
        stored.is_some_and(|stored| stored.own_mutes.remove(id))
    }

    /// The default output was muted as it followed the others and doesn't show
    /// it yet (S525).
    pub(super) fn mute_is_due(&self) -> bool {
        self.asked
            .is_some_and(|asked| asked.followed.is_some() && asked.muted && !asked.shown)
    }

    /// A mute on the default output from here on is its user's once it reads
    /// unmuted.
    pub(super) fn sees_no_mute(&mut self) {
        let unmuted = self.live.as_ref().filter(|live| {
            live.master.model == MasterModel::SystemVolume
                && !live.master.muted
                && !self.rests_in_call
                && !self.mute_is_due()
        });
        if let Some(output) = unmuted.map(|live| live.heard.output.clone()) {
            self.marks_own_mute(&output, false);
        }
    }

    /// Output `id` shows the level written to it at `position`.
    fn rounds(&mut self, id: &str, position: f64) {
        if let Some(kept) = self.follower_mut(id)
            && let Some((written, _)) = &mut kept.lowered
        {
            *written = position;
        }
    }

    /// The settings file was read late: an output's level is this session's,
    /// unless AudioSync had left it there by the file, which then knows its
    /// user's. What AudioSync wrote since stays known.
    pub(super) fn keeps_followers(&self, file: &mut StoredMaster) {
        let Some(stored) = &self.stored else {
            return;
        };
        for (id, now) in &stored.followers {
            let kept = file.followers.entry(id.clone()).or_insert(*now);
            let left_there = kept.lowered.is_some_and(|(position, muted)| {
                (position - now.position).abs() <= ROUNDED && muted == now.muted
            });
            if !left_there {
                *kept = *now;
            }
            let (position, muted) = now.lowered.unwrap_or(now.home());
            kept.wrote(position, muted);
        }
        file.own_mutes.extend(stored.own_mutes.iter().cloned());
    }
}

impl<D: Driver> Controller<D> {
    /// The last output whose volume was the master, once `output` is the
    /// default, with the level and mute it has: a write that hasn't shown
    /// counts as through.
    pub(super) fn last_masters_level(&mut self, output: &str) -> Option<Leaving> {
        let stored = self.system_master.stored.clone()?;
        let last = stored.output.as_ref().filter(|last| {
            stored.system_volume && *last != output && !stored.followers.contains_key(*last)
        })?;
        let read = self.driver.master_reading(last).ok();
        let read = read.filter(|read| !read.hands_free);
        let untagged = self.driver.level_reads_back(0.0).is_some();
        let state = &self.system_master;
        let heard = state.live.as_ref().map(|live| (&live.heard, live.master));
        let known = heard.and_then(|(heard, master)| (heard.output == *last).then_some(master));
        let written = state.written_to.as_ref() == Some(last);
        let asked = state.asked.filter(|asked| written && !asked.shown);
        // A level read past a tagged write may be its user's, so there the quieter counts.
        let asked = asked.filter(|asked| {
            let quieter = |read: MasterReading| {
                asked.position < read.level.position || (asked.muted && !read.muted)
            };
            untagged || read.is_none_or(quieter)
        });
        let pending = state
            .fold
            .filter(|fold| written && !fold.closed && fold.settled_on != fold.target);
        // On Linux a fold counts as through before the output shows it.
        let held = state.holds.get(last).filter(|fold| fold.gone.is_none());
        let held = held.filter(|_| read.is_some()).copied();
        let fold = held.or(pending);
        // Windows says what dB a level has only once it shows: the level it shows tells how its curve lies to S71's.
        let bend = read.map(|read| read.level.db / position_db(read.level.position * 100.0));
        let bend = bend.filter(|bend| bend.is_finite() && *bend > 0.0);
        let bend = bend.unwrap_or(1.0);
        let place = |db: f64| master_for_gain(db / bend) / 100.0;
        let db_at = |position: f64| bend * position_db(position * 100.0);
        let folded = fold.map(|fold| Level {
            position: place(fold.target.db).min(fold.target.position),
            ..fold.target
        });
        // A start was giving it a quieter one of its user's as the fold counted from the level found (S472).
        let set = self.local_volumes.set_unseen(last);
        let own = fold.zip(set).and_then(|(fold, set)| {
            let found = fold.arrival.found;
            let db = db_at(set) + fold.target.db - found.db;
            let position = place(db);
            (set < found.position && db.is_finite()).then_some(Level { position, db })
        });
        let asked_level = asked.map(|asked| Level {
            position: asked.position,
            db: db_at(asked.position),
        });
        let lacks = match (own, folded, asked_level) {
            _ if untagged => None,
            (None, Some(_), _) => Some(Lacks::Place),
            (None, None, None) => None,
            _ => Some(Lacks::Db),
        };
        let level = own
            .or(folded)
            .or(asked_level)
            .or(read.map(|read| read.level))
            .or(known.map(|master| master.level))
            .unwrap_or(Level {
                position: stored.position,
                db: stored.db.unwrap_or(position_db(stored.position * 100.0)),
            });
        let followed = asked.and_then(|asked| Some((asked.follows_late, asked.followed?)));
        // Under a hold it plays as if the fold showed.
        let still_reads = folded.is_some_and(|_| !untagged || own.is_some()) || followed.is_some();
        let still_reads = read.filter(|_| still_reads);
        let reads_db = still_reads.map_or(level.db, |read| read.level.db);
        let passing = followed.filter(|(follows_late, _)| *follows_late);
        let passing = passing.map(|(_, followed)| level.db - followed.cover_db);
        let alone = |(_, followed): (bool, Followed)| followed.mute_alone;
        let mute_alone = folded.is_none() && followed.is_some_and(alone);
        let over = folded.filter(|_| own.is_some());
        let home = state.homes.get(last);
        let home = home.filter(|(at, _)| (at - level.position).abs() <= ROUNDED);
        let read = read.filter(|read| read.mute_known);
        let muted = asked
            .map(|asked| asked.muted)
            .or(read.map(|read| read.muted))
            .or(known.map(|master| master.muted));
        let muted = muted.unwrap_or(false);
        let now = self.driver.awake_clock();
        let mut echo = state.echo.clone();
        if let Some(set) = set.filter(|_| own.is_some() && untagged) {
            // Its events carry no tag, and this write shows before the fold's.
            echo.still_reads(reading_at(set, muted), now);
        }
        let due = (lacks == Some(Lacks::Place)).then_some(now);
        Some(Leaving {
            output: last.clone(),
            level,
            muted,
            echo,
            sent: asked
                .filter(|_| own.is_none())
                .map(|asked| asked.at)
                .or(due),
            reads_db,
            lacks,
            passing: over.map(|fold| fold.db).or(passing),
            written: over,
            mute_alone,
            home: set
                .filter(|_| own.is_some())
                .or(home.map(|(_, home)| *home)),
        })
    }

    /// That output plays on beside the new default from the level it has.
    pub(super) fn plays_on_beside(&mut self, leaving: Leaving) {
        let Leaving {
            output: last,
            level,
            muted,
            echo,
            sent,
            reads_db,
            lacks,
            passing,
            written,
            mute_alone,
            home,
        } = leaving;
        let now = self.driver.awake_clock();
        let state = &mut self.system_master;
        let ours = state.takes_own_mute(&last) && muted;
        let older_db = passing.unwrap_or(f64::NEG_INFINITY);
        let gain_db = follower_gain_db(level.db, reads_db.max(older_db), None);
        let following = Following {
            echo,
            asked: sent.map(|_| (level.db, false)),
            sent,
            sent_db: written
                .or(sent.filter(|_| !mute_alone).map(|_| level))
                .map(|sent| sent.db),
            passing: passing.map(|_| now),
            older_db,
            lacks,
            ..Following::new(reads_db, gain_db)
        };
        if written.is_some() {
            state.holds.remove(&last);
        }
        state.homes.remove(&last);
        if let Some(home) = home {
            state.homes.insert(last.clone(), (level.position, home));
        }
        let Some(stored) = &mut state.stored else {
            return;
        };
        let mut kept = StoredFollower {
            muted: muted && !ours,
            gain_db: stored.gain_db,
            ..StoredFollower::default()
        };
        kept.takes(level);
        kept.found = home;
        kept.wrote(written.unwrap_or(level).position, muted);
        stored.followers.insert(last.clone(), kept);
        state.following.insert(last.clone(), following);
        // Its level is stored here, not as one found before it played (S472).
        self.local_volumes.master_takes(&last);
        // It drives the master no more, and the others' gain may stay where it is.
        self.policy.set_driven(None);
        self.gives_follower_gain(&last, false);
        self.log.log(|| {
            format!(
                "master: output {} plays on at {:.0}% of its own volume",
                label(&self.names, &last),
                level.position * 100.0
            )
        });
    }

    /// Output `id` is the default again: its volume as it stands is the
    /// master, and nothing is written to it.
    pub(super) fn follower_returns(&mut self, id: &str) {
        let unseen = self.system_master.unseen_level(id);
        // `read_heard` gives a level still on its way as if it showed.
        let shows = self.reads(id).map(|read| read.level.db);
        let state = &mut self.system_master;
        let stored = state.stored.as_mut();
        let Some(kept) = stored.and_then(|stored| stored.followers.remove(id)) else {
            return;
        };
        if kept.muted_by_audiosync() {
            state.marks_own_mute(id, true);
        }
        if kept.found.is_none() {
            state.homes.remove(id);
        } else if let Some((at, _)) = state.homes.get_mut(id) {
            *at = kept.lowered.unwrap_or(kept.home()).0;
        }
        self.policy.set_follower(id, None);
        let Some(following) = state.following.remove(id) else {
            return;
        };
        // Under 5 too: only AudioSync's way down may have taken it to 0 (S493).
        if following.asked.is_some() && kept.position > 0.0 {
            let key = unmute_key(id, state.port.as_deref());
            state.unmute.outputs.insert(key, kept.position * 100.0);
        }
        let level_db = match following.asked {
            // Silent: the one before that.
            Some((level_db, _)) => level_db,
            // Its volume didn't answer, so the gain took all of it.
            None => following.reads_db + following.gain_db,
        };
        // Only a level AudioSync wrote counts: the gain takes what doesn't show of it yet, and the
        // row what it leaves over.
        let shows_db = shows.unwrap_or(following.reads_db);
        let left_db = following.sent_db.map_or(0.0, |sent_db| {
            // Nobody looks at a level that shows under a silent master; one gone up since is its user's.
            let last_db = unseen.map_or(following.reads_db.min(shows_db), |_| sent_db);
            follower_gain_db(level_db, last_db, None)
        });
        if let Some((level, muted)) = unseen
            && let Some(at) = following.late()
        {
            let mut followed = Followed {
                db: following.sent_db,
                older_db: following.older_db,
                cover_db: 0.0,
                mute_alone: following.sent_db.is_none(),
            };
            followed.reads(shows_db);
            state.written_to = Some(id.to_owned());
            state.echo = following.echo;
            state.asked = Some(Asked {
                position: level.position,
                muted,
                shown: following.sent.is_none(),
                follows_late: following.passing.is_some(),
                at_rest: false,
                followed: Some(followed),
                at,
            });
        }
        self.row_takes(id, left_db);
    }

    /// The row of the default output `id` takes the way down that its volume
    /// didn't (S528).
    pub(super) fn row_takes(&mut self, id: &str, left_db: f64) {
        if left_db.is_finite()
            && left_db < 0.0
            && let Some(row) = self.row_heard(id)
        {
            self.gives_row(id, follower_row(row, left_db));
        }
    }

    /// Whether output `id` goes down with the others now.
    fn follows_the_others(&self, id: &str) -> bool {
        let state = &self.system_master;
        let heard = state.live.as_ref().map(|live| live.heard.output.as_str());
        heard != Some(id)
            && !self.leaves_system_outputs
            && self.session.is_some()
            && self.policy.settings(id).enabled
            && self.present.iter().any(|endpoint| endpoint.id == id)
    }

    fn followers(&self) -> Vec<String> {
        let stored = self.system_master.stored.iter();
        stored
            .flat_map(|stored| stored.followers.keys())
            .cloned()
            .collect()
    }

    /// The others play at another gain, or somewhere else: every output that
    /// follows goes where that takes it (S529).
    pub(in crate::audio::controller) fn lower_followers(&mut self) {
        if self.system_master.rests() {
            return;
        }
        for id in self.followers() {
            if self.follows_the_others(&id) {
                self.lower_follower(&id);
            }
        }
    }

    /// Output `id` is about to play. One folded by a version that kept no
    /// level for it goes down from the one it has now (S529).
    pub(in crate::audio::controller) fn starts_beside(&mut self, id: &str, in_call: bool) {
        if !self.follows_the_others(id) || self.system_master.live.is_none() {
            return;
        }
        let state = &mut self.system_master;
        if let Some(following) = state.following.get_mut(id) {
            // Back from an unplug it may read anything.
            following.asked = None;
        } else if state.follower(id).is_none() {
            let folded = |stored: &StoredMaster| {
                stored.folded.contains(id) && stored.output.as_deref() != Some(id)
            };
            if in_call || !state.stored.as_ref().is_some_and(folded) {
                return;
            }
            let Ok(read) = self.driver.master_reading(id) else {
                return;
            };
            // What its start just set may still have to show (S472).
            let set = self.local_volumes.set_unseen(id);
            let set = set.filter(|set| (set - read.level.position).abs() > ROUNDED);
            let level = match set {
                Some(position) => Level {
                    position,
                    db: position_db(position * 100.0),
                },
                None => read.level,
            };
            let mut kept = StoredFollower::default();
            kept.takes(level);
            kept.muted = read.muted;
            let found = self.local_volumes.stored.found.get(id).copied();
            kept.found = found.filter(|found| (found - level.position).abs() > ROUNDED);
            kept.wrote(level.position, read.muted);
            let mut following = Following::new(level.db, f64::NEG_INFINITY);
            let tagged = self.driver.level_reads_back(0.0).is_none();
            following.lacks = set.filter(|_| tagged).map(|_| Lacks::Db);
            let shown = reading_at(read.level.position, read.muted);
            self.note_write(&mut following.echo, shown, level.position, read.muted);
            self.local_volumes.master_takes(id);
            let state = &mut self.system_master;
            state.following.insert(id.to_owned(), following);
            if let Some(stored) = &mut state.stored {
                stored.followers.insert(id.to_owned(), kept);
            }
        }
        if !self.system_master.rests() {
            self.lower_follower(id);
        }
    }

    /// Writes output `id`'s way down to its own volume, or takes it as a gain
    /// where the volume doesn't take it (S525, S526, S528).
    fn lower_follower(&mut self, id: &str) {
        self.system_master.stopped_on = None;
        if !self.system_master.following.contains_key(id) {
            let own_db = self.system_master.follower(id).map(|kept| kept.own_db());
            let following = Following::new(own_db.unwrap_or(0.0), f64::NEG_INFINITY);
            let state = &mut self.system_master;
            state.following.insert(id.to_owned(), following);
            if state.takes_own_mute(id)
                && let Some(kept) = state.follower_mut(id)
            {
                kept.wrote(kept.home().0, true);
            }
            // Its user may have set it since it last played.
            self.follower_takes(id);
        }
        let gain_db = position_db(self.policy.master());
        let silent = !gain_db.is_finite();
        let state = &self.system_master;
        let (Some(kept), Some(following)) = (state.follower(id), state.following.get(id)) else {
            return;
        };
        let level_db = match following.asked {
            // Muted where it stands.
            Some((level_db, _)) if silent => level_db,
            _ if silent => kept.own_db(),
            _ => kept.level_db(gain_db),
        };
        let waits = state.holds.contains_key(id) || self.device_volumes.is_stalled(id);
        if following.asked == Some((level_db, silent)) && !waits {
            return;
        }
        let own_db = kept.own_db();
        let last_db = following.sent_db.unwrap_or(own_db);
        let sent_own = last_db == own_db;
        let lacks = following.lacks;
        let was_silent = following.asked.is_some_and(|(_, silent)| silent);
        let before = if was_silent {
            f64::NEG_INFINITY
        } else {
            following.gain_db
        };
        let found = if waits { None } else { self.reads(id) };
        let Some(found) = found.filter(|found| !found.hands_free) else {
            if let Some(following) = self.system_master.following.get_mut(id) {
                following.asked = None;
                following.sent_db = Some(last_db);
                following.gain_db = follower_gain_db(level_db, following.reads_db, None);
            }
            self.gives_follower_gain(id, silent);
            return;
        };
        let settled = following_settled(&self.system_master, id);
        let (last, last_mute) = kept.lowered.unwrap_or(kept.home());
        let lowest_db = level_db.max(found.lowest_db);
        let own = lowest_db >= own_db;
        let position = if silent {
            last
        } else if own {
            kept.position
        } else {
            (master_for_gain(lowest_db) / 100.0).min(kept.position)
        };
        // Written again it would undo a move its user makes meanwhile; one lower may still have to show.
        let there = (found.level.position - position).abs() <= POSITION_SLACK && sent_own;
        let stays = silent || (own && there);
        let level = if stays {
            Ok(())
        } else if lacks == Some(Lacks::Db) || (own && lacks.is_none()) {
            self.driver.set_endpoint_level(id, position as f32)
        } else {
            self.driver.set_endpoint_db(id, lowest_db)
        };
        // After the level, so an unmute never plays the old one.
        // At 0 it is silent as it is, and a raise there unmutes nothing.
        let muted = kept.muted || (silent && kept.position > 0.0);
        let mute = if settled && found.muted == muted {
            Ok(())
        } else {
            self.driver.set_endpoint_mute(id, muted)
        };
        let now = self.driver.awake_clock();
        let Some(mut following) = self.system_master.following.remove(id) else {
            return;
        };
        let shown = reading_at(found.level.position, found.muted);
        self.note_write(&mut following.echo, shown, position, muted);
        let unshown = !settled && (last - position).abs() > ROUNDED;
        following.passing = (unshown || following.passing.is_some()).then_some(now);
        following.asked = Some((level_db, silent));
        following.sent = (level.is_ok() || mute.is_ok()).then_some(now);
        if !stays {
            following.sent_db = Some(match level {
                Ok(()) if own => own_db,
                Ok(()) => lowest_db,
                Err(_) => last_db,
            });
        }
        following.sent_over = (found.level.position, found.muted);
        following.mute_passes = !settled && (following.mute_passes || last_mute != muted);
        following.gain_db = before;
        self.system_master
            .following
            .insert(id.to_owned(), following);
        if let Some(kept) = self.system_master.follower_mut(id) {
            let (at, was_muted) = kept.lowered.unwrap_or(kept.home());
            kept.wrote(
                if level.is_ok() { position } else { at },
                if mute.is_ok() { muted } else { was_muted },
            );
        }
        for result in [&level, &mute] {
            if result.is_err() {
                // Once, not at each step of a drag.
                if before > -1.0 || !before.is_finite() {
                    self.log.log(|| {
                        format!(
                            "master: output {} keeps its volume and goes down by gain: {}",
                            label(&self.names, id),
                            outcome(result)
                        )
                    });
                }
                self.stalls(id, result);
            }
        }
        self.follower_shows(id, level.is_err());
        self.gives_follower_gain(id, silent);
    }

    /// Output `id`'s volume as it reads now, none while it doesn't.
    fn reads(&mut self, id: &str) -> Option<MasterReading> {
        let read = self.driver.master_reading(id);
        if self.stalls(id, &read) {
            return None;
        }
        read.ok()
    }

    /// Takes what output `id` reads after a write, which it may still have to
    /// show: until then it is no louder than before (S525). `refused`: it
    /// won't.
    fn follower_shows(&mut self, id: &str, refused: bool) {
        let stalled = self.device_volumes.is_stalled(id);
        let read = if stalled { None } else { self.reads(id) };
        let Some(read) = read.filter(|read| !read.hands_free) else {
            if let Some(following) = self.system_master.following.get_mut(id)
                && let Some((level_db, false)) = following.asked
            {
                following.gain_db = follower_gain_db(level_db, following.reads_db, None);
            }
            return;
        };
        let now = self.driver.awake_clock();
        let tagged = self.driver.level_reads_back(0.0).is_none();
        let Some(following) = self.system_master.following.get_mut(id) else {
            return;
        };
        let heard_db = following.reads_db + following.gain_db;
        following.reads_db = read.level.db;
        let lacks = following.lacks;
        let Some((mut level_db, silent)) = following.asked else {
            return;
        };
        let home = self.system_master.homes.get(id).copied();
        let Some(kept) = self.system_master.follower_mut(id) else {
            return;
        };
        let own_db = kept.own_db();
        let says = lacks.filter(|lacks| match lacks {
            _ if silent => false,
            Lacks::Db => (read.level.position - kept.position).abs() <= ROUNDED,
            Lacks::Place => (read.level.db - own_db).abs() < 1.0,
        });
        if says == Some(Lacks::Db) {
            let mut db = read.level.db;
            if let Some((_, home)) = home
                && db < 0.0
            {
                // Found at its top, a card tells how its curve lies only now, and a fold's way is in dB.
                let bent = db / position_db(kept.position * 100.0);
                db = own_db
                    + (db - own_db) * position_db(home * 100.0)
                        / position_db(kept.position * 100.0);
                kept.position = (master_for_gain(db / bent) / 100.0).min(home);
            }
            kept.db = Some(db).filter(|db| db.is_finite());
            if level_db >= own_db {
                level_db = db;
            }
        } else if says.is_some() {
            kept.position = read.level.position;
        }
        let (position, muted) = kept.lowered.unwrap_or(kept.home());
        let Some(following) = self.system_master.following.get_mut(id) else {
            return;
        };
        if says.is_some() {
            following.lacks = None;
            following.asked = home.is_none().then_some((level_db, false));
        }
        let near = (read.level.position - position).abs() <= ROUNDED
            || (tagged && (read.level.db - level_db).abs() < 1.0);
        let shown = (silent || near) && (read.muted == muted || !read.mute_known);
        let late = following
            .late()
            .is_none_or(|sent| now.saturating_sub(sent) > LATE_WRITE);
        // Between a mute and an unmute it may read like the last before the first shows.
        if (shown && !following.mute_passes) || late {
            following.sent = None;
        }
        following.passing = following.passing.filter(|_| !late);
        // Writes show in order, so none passes any more, unless this one went over the level it has.
        if late || (shown && (following.sent_over.0 - position).abs() > ROUNDED) {
            following.older_db = f64::NEG_INFINITY;
        }
        if !silent {
            let before = (!shown && !late && !refused).then_some(heard_db);
            let loudest_db = read.level.db.max(following.older_db);
            following.gain_db = follower_gain_db(level_db, loudest_db, before);
        }
        if shown && tagged && !silent {
            self.system_master.rounds(id, read.level.position);
        }
    }

    fn follower_reads(&mut self, id: &str) {
        self.follower_shows(id, false);
        let silent = position_db(self.policy.master()) == f64::NEG_INFINITY;
        self.gives_follower_gain(id, silent);
    }

    fn gives_follower_gain(&mut self, id: &str, silent: bool) {
        let gain_db = self
            .system_master
            .following
            .get(id)
            .map_or(0.0, |following| following.gain_db);
        let position = if silent {
            0.0
        } else {
            master_for_gain(gain_db)
        };
        self.policy.set_follower(id, Some(position));
        self.apply_gain(id);
    }

    /// Writes that may show now, and outputs whose volume couldn't be written
    /// before.
    pub(super) fn settle_followers(&mut self) {
        let state = &self.system_master;
        let sent = state.following.iter();
        let sent: Vec<String> = sent
            .filter(|(_, following)| following.late().is_some())
            .map(|(id, _)| id.clone())
            .collect();
        for id in sent {
            if self.follows_the_others(&id) {
                self.follower_reads(&id);
            }
        }
        self.lower_followers();
    }

    /// Output `id` is listed again: another level than it had is no move of
    /// its user's, and AudioSync's gain is due for the rest.
    pub(in crate::audio::controller) fn follower_is_back(&mut self, id: &str) {
        if !self.system_master.following.contains_key(id) {
            return;
        }
        let read = self.reads(id);
        if let Some(read) = read.filter(|read| !read.hands_free)
            && let Some(following) = self.system_master.following.get_mut(id)
        {
            let heard_db = following.reads_db + following.gain_db;
            following.reads_db = read.level.db;
            following.gain_db = (heard_db - read.level.db).min(0.0);
        }
    }

    /// Output `id`'s own volume changed in the system; `own` when only
    /// AudioSync's writes did it.
    pub(in crate::audio::controller) fn follower_moved(&mut self, id: &str, own: bool) {
        let now = self.driver.awake_clock();
        let Some(reading) = self.device_volumes.reading(id) else {
            return;
        };
        let Some(following) = self.system_master.following.get_mut(id) else {
            return;
        };
        if own && reading.volume.is_some() {
            let sent_db = following.sent_db;
            let Some(read) = self.reads(id) else {
                return;
            };
            let last = self.system_master.follower(id);
            let last = last.and_then(|kept| kept.lowered);
            // A level further off is an earlier write's, and the last is still to show.
            let rounded = last.is_some_and(|(last, _)| {
                (read.level.position - last).abs() <= ROUNDED
                    || sent_db.is_some_and(|sent_db| (read.level.db - sent_db).abs() < 1.0)
            });
            if rounded {
                self.system_master.rounds(id, read.level.position);
            }
        } else if !following.echo.echoes(reading, now) {
            self.follower_takes(id);
        }
        // Once its time is up, the gain stands in for a level that shows only now.
        let late = self.system_master.following.get(id);
        if late.is_some_and(|following| following.late().is_none()) && self.follows_the_others(id) {
            self.follower_reads(id);
        }
    }

    /// What output `id` reads that AudioSync didn't write is its user's: the
    /// level it has from here, with the others' gain now (S529), or the mute
    /// it gets back (S526).
    pub(in crate::audio::controller) fn follower_takes(&mut self, id: &str) {
        if !self.system_master.has_follower(id) {
            return;
        }
        if let Some(read) = self.reads(id).filter(|read| !read.hands_free)
            && self.follower_moves_to(id, read)
            && self.follows_the_others(id)
        {
            let silent = position_db(self.policy.master()) == f64::NEG_INFINITY;
            self.gives_follower_gain(id, silent);
        }
    }

    /// AudioSync's own System slider set output `id` to `position`: its user's
    /// level from here, also while the output has yet to show it (S197).
    pub(in crate::audio::controller) fn follower_set(&mut self, id: &str, position: f64) {
        let following = self.system_master.following.get(id);
        let gain_db = following.map(|following| following.gain_db);
        let read = self.reads(id).filter(|read| !read.hands_free);
        let read = read.filter(|read| (read.level.position - position).abs() > ROUNDED);
        let (Some(gain_db), Some(read)) = (gain_db, read) else {
            self.follower_takes(id);
            return;
        };
        let db = position_db(position * 100.0);
        let picked = MasterReading {
            level: Level { position, db },
            muted: false,
            ..read
        };
        let moved = self.follower_moves_to(id, picked);
        let now = self.driver.awake_clock();
        let tagged = self.driver.level_reads_back(0.0).is_none();
        let Some(mut following) = self.system_master.following.remove(id) else {
            return;
        };
        following.reads_db = read.level.db;
        if moved {
            let shown = reading_at(read.level.position, read.muted);
            self.note_write(&mut following.echo, shown, position, false);
            following.gain_db = gain_db;
            following.lacks = tagged.then_some(Lacks::Db);
            following.sent = Some(now);
            following.sent_db = Some(db);
            following.sent_over = (read.level.position, read.muted);
        }
        let state = &mut self.system_master;
        state.following.insert(id.to_owned(), following);
        if moved && self.follows_the_others(id) {
            self.follower_reads(id);
        }
    }

    /// Takes a move of its user's from `read`; whether its level is one.
    fn follower_moves_to(&mut self, id: &str, read: MasterReading) -> bool {
        let Some(kept) = self.system_master.follower(id) else {
            return false;
        };
        // Before a start is through, the others are still where the last left them.
        let gain_db = if self.system_master.rests() {
            f64::NAN
        } else {
            position_db(self.policy.master())
        };
        let (position, written) = kept.lowered.unwrap_or(kept.home());
        let moved = (read.level.position - position).abs() > ROUNDED;
        // A mute still on its way stays AudioSync's, whatever its user moves first.
        let waits = self
            .system_master
            .following
            .get(id)
            .is_some_and(|following| {
                let before = following.sent_over.1 == read.muted;
                following.sent.is_some() && (before || following.mute_passes)
            })
            && read.muted != written;
        let muted = if waits { written } else { read.muted };
        let mutes = read.mute_known && muted != written;
        if let Some(following) = self.system_master.following.get_mut(id) {
            following.reads_db = read.level.db;
        }
        if !moved && !mutes {
            return false;
        }
        let last = self
            .system_master
            .stored
            .as_ref()
            .and_then(|stored| stored.gain_db);
        if let Some(kept) = self.system_master.follower_mut(id) {
            if mutes {
                kept.muted = muted;
            }
            if moved {
                kept.takes(read.level);
                kept.gain_db = Some(gain_db).filter(|gain| gain.is_finite()).or(last);
            }
            kept.wrote(read.level.position, muted);
        }
        if let Some(following) = self.system_master.following.get_mut(id) {
            if moved {
                following.lacks = None;
                let mute_passes = following.mute_passes;
                following.sent = following.sent.filter(|_| waits || mute_passes);
                following.gain_db = 0.0;
                following.asked = Some((read.level.db, gain_db == f64::NEG_INFINITY));
                following.sent_db = None;
            }
        }
        moved
    }

    /// Gives back the level of every output that no longer plays through
    /// AudioSync, but not of the one the system's sound goes to (S527). It
    /// waits while an output fades or the default isn't back yet.
    pub(in crate::audio::controller) fn release_followers(&mut self) {
        if !self.retiring.is_empty() || self.leaves_system_outputs {
            return;
        }
        let now = self.driver.awake_clock();
        let unseen = |following: &Following| {
            following
                .late()
                .is_some_and(|sent| now.saturating_sub(sent) <= LATE_WRITE)
        };
        let ids = self.followers();
        if self.session.is_none() {
            // What the default plays at a stop is its own level from there.
            let homes = &mut self.system_master.homes;
            homes.retain(|id, _| ids.contains(id));
        }
        let rests: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.follows_the_others(id))
            .collect();
        for id in &rests {
            let gone = !self.present.iter().any(|endpoint| endpoint.id == *id);
            // Pulled where the gain stands in for its volume, it still has a way down to come back to.
            let stands_in = |following: &Following| gone && following.gain_db < 0.0;
            let state = &mut self.system_master;
            let waits = state
                .follower(id)
                .is_some_and(|kept| kept.lowered.is_some())
                || (state.following.get(id))
                    .is_some_and(|following| unseen(following) || stands_in(following));
            if !waits {
                state.following.remove(id);
                self.policy.set_follower(id, None);
            }
        }
        let lowered = |id: &String| {
            let kept = self.system_master.follower(id);
            kept.is_some_and(|kept| kept.lowered.is_some())
        };
        let rests: Vec<String> = rests.into_iter().filter(lowered).collect();
        if rests.is_empty() {
            return;
        }
        if self.system_master.stopped_on.is_none() || self.session.is_some() {
            self.system_master.stopped_on = self.settled_default();
        }
        let Some(default) = self.system_master.stopped_on.clone() else {
            return;
        };
        let present = |id: &String| self.present.iter().any(|endpoint| endpoint.id == *id);
        let rests: Vec<String> = rests.into_iter().filter(present).collect();
        for id in rests {
            let Some(read) = self.reads(&id).filter(|read| !read.hands_free) else {
                continue;
            };
            let unseen = self.system_master.following.get(&id).is_some_and(unseen);
            if default == id {
                self.stays_as_it_plays(&id, read);
                continue;
            }
            // Still at the level from before AudioSync's last write, which shows late.
            let older = |following: &Following| {
                let (position, muted) = following.sent_over;
                (read.level.position - position).abs() <= ROUNDED && read.muted == muted
            };
            let older = self.system_master.following.get(&id).is_some_and(older);
            if !unseen && !older {
                self.follower_takes(&id);
            }
            let Some(kept) = self.system_master.follower(&id) else {
                continue;
            };
            let (position, muted) = kept.home();
            let mut back = Ok(());
            if unseen || (read.level.position - position).abs() > POSITION_SLACK {
                back = self.driver.set_endpoint_level(&id, position as f32);
            }
            if back.is_ok() && (unseen || read.muted != muted) {
                back = self.driver.set_endpoint_mute(&id, muted);
            }
            let mut following = self
                .system_master
                .following
                .remove(&id)
                .unwrap_or_else(|| Following::new(read.level.db, f64::NEG_INFINITY));
            let shown = reading_at(read.level.position, read.muted);
            self.note_write(&mut following.echo, shown, position, muted);
            following.sent = Some(now);
            following.asked = None;
            following.sent_db = None;
            following.gain_db = f64::NEG_INFINITY;
            let state = &mut self.system_master;
            state.following.insert(id.clone(), following);
            self.policy.set_follower(&id, None);
            if let Some(kept) = state.follower_mut(&id) {
                kept.lowered = None;
            }
            let rested = state.live.as_ref().map(|live| &live.heard);
            let rested = rested.filter(|heard| heard.output == id && !heard.streaming);
            if let Some(heard) = rested.cloned() {
                let reading = self.read_heard(&heard);
                self.master_rests(heard, reading, false);
            }
            self.log.log(|| {
                format!(
                    "master: output {} back at {:.0}% of its own volume: {}",
                    label(&self.names, &id),
                    position * 100.0,
                    outcome(&back)
                )
            });
        }
    }

    /// The system's sound goes to output `id` as it stops playing through
    /// AudioSync: what it plays at is its level from there, but a mute of
    /// AudioSync's stays AudioSync's (S527).
    fn stays_as_it_plays(&mut self, id: &str, read: MasterReading) {
        let unseen = self.system_master.unseen_level(id);
        let (level, muted) = unseen.unwrap_or((read.level, read.muted));
        let state = &mut self.system_master;
        state.following.remove(id);
        let gain_db = state.stored.as_ref().and_then(|stored| stored.gain_db);
        let Some(kept) = state.follower_mut(id) else {
            return;
        };
        let ours = muted && kept.muted_by_audiosync();
        kept.takes(level);
        kept.muted = muted && !ours;
        kept.gain_db = gain_db;
        kept.lowered = None;
        if ours {
            state.marks_own_mute(id, true);
        }
    }

    /// The default output, once nothing of AudioSync's is left in its place;
    /// while a stream runs, the one heard.
    fn settled_default(&mut self) -> Option<String> {
        let (output, stand_in) = self.heard_output()?;
        if self.session.is_some() {
            return Some(output);
        }
        if stand_in.is_some() {
            return None;
        }
        // A stop may still take it off the silent output with no record left (S469).
        let owes = self.default_switch.record().is_some() || self.default_switch.engaged();
        let chosen = self.policy.enabled_ids();
        let switch = &self.default_switch;
        let silent = self.default_output.as_mut().and_then(|(endpoints, _)| {
            let listed = endpoints.endpoints().ok()?;
            switch.silent(&listed, &chosen)
        });
        (!owes || silent.as_ref() != Some(&output)).then_some(output)
    }

    /// The outputs that follow, each at its own volume (S525).
    pub(super) fn followers_own(&self) -> BTreeMap<String, DeviceVolume> {
        self.followers()
            .into_iter()
            .filter(|id| self.follows_the_others(id))
            .filter_map(|id| {
                let kept = self.system_master.follower(&id)?;
                Some((id, reading_at(kept.position, kept.muted)))
            })
            .collect()
    }
}

fn following_settled(state: &SystemMaster, id: &str) -> bool {
    let following = state.following.get(id);
    following.is_none_or(|following| following.sent.is_none())
}
