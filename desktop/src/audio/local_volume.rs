//! A local output's own Windows volume, remembered per endpoint ID (S472):
//! the level it last had while it played through AudioSync is set again
//! before its first audio, unless the level was changed in Windows since,
//! and the level it was found at goes back after its last. The controller
//! does the endpoint part.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Two levels closer than this are the same level.
const SAME: f64 = 0.001;

/// What the settings file keeps, levels 0 to 1 by endpoint ID.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalVolumes {
    /// The level each output last had while it played through AudioSync.
    pub remembered: BTreeMap<String, f64>,
    /// The level each output had when it started playing, to put back when
    /// it stops; stored, so one a crash left behind goes back at the next launch.
    pub found: BTreeMap<String, f64>,
    /// The level each output was left at when it last stopped playing; a
    /// different level at its next switch-on was set in Windows since, and wins.
    pub left: BTreeMap<String, f64>,
}

impl LocalVolumes {
    pub fn is_empty(&self) -> bool {
        self.remembered.is_empty() && self.found.is_empty() && self.left.is_empty()
    }

    /// Drops levels that aren't numbers and keeps the rest within 0 to 1.
    #[must_use]
    pub fn clamped(self) -> LocalVolumes {
        let clamp = |levels: BTreeMap<String, f64>| {
            levels
                .into_iter()
                .filter(|(_, level)| level.is_finite())
                .map(|(id, level)| (id, level.clamp(0.0, 1.0)))
                .collect()
        };
        LocalVolumes {
            remembered: clamp(self.remembered),
            found: clamp(self.found),
            left: clamp(self.left),
        }
    }
}

/// Has the levels on disk as it returns.
pub type LevelSaver = Box<dyn FnMut(&LocalVolumes) -> Result<(), String> + Send>;

/// The stored levels and the outputs playing through AudioSync now.
#[derive(Debug, Default)]
pub struct LocalVolumeMemory {
    pub stored: LocalVolumes,
    playing: BTreeSet<String>,
    /// Outputs whose level couldn't be read at a start that hasn't worked yet.
    unread: BTreeSet<String>,
    /// The level each output read as its start set another, until it reads any other.
    unseen: BTreeMap<String, f64>,
}

impl LocalVolumeMemory {
    /// Takes in levels read from the settings file; an output playing now
    /// keeps the level it was found at, unless the file holds one for it.
    pub fn replace(&mut self, stored: LocalVolumes) {
        let playing = self.playing.iter();
        let kept: Vec<(String, f64)> = playing
            .filter_map(|id| Some((id.clone(), *self.stored.found.get(id)?)))
            .collect();
        self.stored = stored;
        // The file's found level wins: one a crash left is the level from before AudioSync.
        for (id, level) in kept {
            self.stored.found.entry(id).or_insert(level);
        }
    }

    pub fn playing(&self) -> impl Iterator<Item = &String> {
        self.playing.iter()
    }

    /// Output `id` starts playing; `current` is its level now, `None` when
    /// it can't be read. Returns the level to set before its first audio,
    /// `None` to leave it as found.
    pub fn switched_on(&mut self, id: &str, current: Option<f64>) -> Option<f64> {
        if !self.playing.insert(id.to_owned()) {
            return None;
        }
        self.unseen.remove(id);
        let Some(current) = current else {
            self.unread.insert(id.to_owned());
            return None;
        };
        let stored = &mut self.stored;
        // One a crash left set keeps the level it had before AudioSync.
        stored.found.entry(id.to_owned()).or_insert(current);
        let unchanged = stored
            .left
            .get(id)
            .is_some_and(|was| (was - current).abs() < SAME);
        match stored.remembered.get(id) {
            Some(&level) if unchanged => ((level - current).abs() >= SAME).then(|| {
                self.unseen.insert(id.to_owned(), current);
                level
            }),
            _ => {
                stored.remembered.insert(id.to_owned(), current);
                None
            }
        }
    }

    /// Output `from` is listed under the new ID `to` (S384), whose level
    /// reads `current`: its remembered level follows; a found level owed to
    /// `from` stays stored under it.
    pub fn moved(&mut self, from: &str, to: &str, current: Option<f64>) {
        self.stored.left.remove(from);
        if let Some(level) = self.stored.remembered.remove(from) {
            self.stored.remembered.insert(to.to_owned(), level);
            if let Some(current) = current {
                self.stored.left.insert(to.to_owned(), current);
            }
        }
    }

    /// Output `id` started playing: a later failed reopen leaves its level alone.
    pub fn started(&mut self, id: &str) {
        self.unread.remove(id);
    }

    /// Output `id`'s start failed: one whose level couldn't be read leaves
    /// the decision to the next start try, which may read it.
    pub fn start_refused(&mut self, id: &str) {
        if self.unread.remove(id) {
            self.playing.remove(id);
        }
    }

    /// The device refused the level `switched_on` returned: it keeps its
    /// own, so there is nothing to put back.
    pub fn refused(&mut self, id: &str) {
        self.unseen.remove(id);
        self.stored.found.remove(id);
    }

    /// Output `id`'s own volume is the master now (S494): it is neither set
    /// nor put back.
    pub fn master_takes(&mut self, id: &str) {
        self.unread.remove(id);
        self.playing.remove(id);
        self.stored.found.remove(id);
        self.stored.left.remove(id);
    }

    /// The device reports `level`: while the output plays, that is the
    /// level to remember, but not the one from before a start set another.
    pub fn reported(&mut self, id: &str, level: f64) {
        let before = self.unseen.get(id);
        if before.is_some_and(|before| (before - level).abs() < SAME) {
            return;
        }
        if self.playing.contains(id) && self.stored.found.contains_key(id) {
            self.unseen.remove(id);
            self.stored.remembered.insert(id.to_owned(), level);
        }
    }

    /// The level the last start of output `id` set, while the output still
    /// read another as it last played.
    pub fn set_unseen(&self, id: &str) -> Option<f64> {
        let unseen = self.unseen.contains_key(id);
        self.stored.remembered.get(id).copied().filter(|_| unseen)
    }

    /// The user set `level` on the output's System slider: remembered
    /// whether or not it plays. Off, the level the endpoint `reads` then
    /// counts as the one AudioSync left, so a later change in Windows wins.
    pub fn chosen(&mut self, id: &str, level: f64, reads: Option<f64>) {
        self.stored.remembered.insert(id.to_owned(), level);
        if !self.playing.contains(id) {
            match reads {
                Some(reads) => self.stored.left.insert(id.to_owned(), reads),
                None => self.stored.left.remove(id),
            };
        }
    }

    /// Output `id` stopped playing: returns the level to put back, `None`
    /// to leave it.
    pub fn switched_off(&mut self, id: &str) -> Option<f64> {
        self.unread.remove(id);
        self.unseen.remove(id);
        if !self.playing.remove(id) {
            return None;
        }
        let found = self.stored.found.remove(id);
        match found {
            Some(level) => self.stored.left.insert(id.to_owned(), level),
            None => self.stored.left.remove(id),
        };
        found
    }

    /// At launch, before anything plays: the found levels a crash left on
    /// the outputs read now (`current`), to put back. One whose level was
    /// changed in Windows since keeps it; one not read waits. One that reads
    /// its found level got it back just before the end: its remembered level
    /// stays, but not a louder one, which may be older than the last one set.
    pub fn recover(&mut self, current: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
        let mut back = BTreeMap::new();
        let stored = &mut self.stored;
        let left: Vec<(String, f64)> = stored
            .found
            .iter()
            .filter(|(id, _)| !self.playing.contains(*id))
            .map(|(id, level)| (id.clone(), *level))
            .collect();
        for (id, level) in left {
            let Some(&now) = current.get(&id) else {
                continue;
            };
            stored.found.remove(&id);
            if stored
                .remembered
                .get(&id)
                .is_some_and(|kept| (kept - now).abs() < SAME)
            {
                back.insert(id.clone(), level);
                stored.left.insert(id, level);
            } else {
                let level = match stored.remembered.get(&id) {
                    Some(&kept) if (level - now).abs() < SAME => kept.min(now),
                    _ => now,
                };
                stored.left.insert(id.clone(), now);
                stored.remembered.insert(id, level);
            }
        }
        back
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "headphones";

    fn levels(level: f64) -> BTreeMap<String, f64> {
        BTreeMap::from([(ID.to_owned(), level)])
    }

    // covers: S472
    #[test]
    fn the_first_switch_on_leaves_the_level_and_the_next_sets_the_one_last_played() {
        let mut memory = LocalVolumeMemory::default();
        assert_eq!(memory.switched_on(ID, Some(0.18)), None);
        memory.reported(ID, 0.6);
        assert_eq!(
            memory.switched_off(ID),
            Some(0.18),
            "the found level goes back"
        );
        assert_eq!(memory.switched_on(ID, Some(0.18)), Some(0.6));
        assert_eq!(
            memory.switched_on(ID, Some(0.18)),
            None,
            "once per switch-on"
        );
    }

    // covers: S472
    #[test]
    fn a_level_changed_in_windows_since_wins() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.18));
        memory.reported(ID, 0.6);
        memory.switched_off(ID);
        assert_eq!(memory.switched_on(ID, Some(0.4)), None);
        assert_eq!(memory.stored.remembered, levels(0.4));
    }

    // covers: S472
    #[test]
    fn a_level_read_before_the_one_a_start_set_shows_is_not_remembered() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.9));
        memory.reported(ID, 0.53);
        for _ in 0..2 {
            assert_eq!(memory.switched_off(ID), Some(0.9));
            assert_eq!(memory.switched_on(ID, Some(0.9)), Some(0.53));
            memory.reported(ID, 0.9);
        }
        memory.reported(ID, 0.53);
        memory.reported(ID, 0.9);
        assert_eq!(memory.stored.remembered, levels(0.9), "its user's own move");
    }

    // covers: S472
    #[test]
    fn a_refused_level_puts_nothing_back_and_an_unread_one_remembers_nothing() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.18));
        memory.reported(ID, 0.6);
        memory.switched_off(ID);
        assert_eq!(memory.switched_on(ID, Some(0.18)), Some(0.6));
        memory.refused(ID);
        assert_eq!(memory.switched_off(ID), None);
        let mut unread = LocalVolumeMemory::default();
        assert_eq!(unread.switched_on(ID, None), None);
        unread.reported(ID, 0.6);
        assert!(unread.stored.is_empty());
        assert_eq!(
            unread.switched_off(ID),
            None,
            "never played, so not stopped"
        );
    }

    // covers: S472
    #[test]
    fn a_start_try_whose_level_cant_be_read_leaves_the_decision_to_the_next_try() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.18));
        memory.reported(ID, 0.6);
        memory.switched_off(ID);
        assert_eq!(memory.switched_on(ID, None), None);
        memory.start_refused(ID);
        assert_eq!(memory.switched_on(ID, Some(0.18)), Some(0.6));
    }

    // covers: S472
    #[test]
    fn an_output_started_without_a_level_read_keeps_its_level_until_switched_off() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.18));
        memory.reported(ID, 0.6);
        memory.switched_off(ID);
        assert_eq!(memory.switched_on(ID, None), None);
        assert_eq!(memory.switched_on(ID, Some(0.18)), None, "already playing");
        assert_eq!(
            memory.switched_off(ID),
            None,
            "nothing found, nothing put back"
        );
    }

    // covers: S472
    #[test]
    fn a_crash_left_level_goes_back_at_launch_unless_changed_since() {
        let mut crashed = LocalVolumeMemory::default();
        crashed.switched_on(ID, Some(0.18));
        crashed.reported(ID, 0.6);
        let stored = crashed.stored.clone();

        let mut still = LocalVolumeMemory {
            stored: stored.clone(),
            ..LocalVolumeMemory::default()
        };
        assert_eq!(
            still.recover(&BTreeMap::new()),
            BTreeMap::new(),
            "not read: waits"
        );
        assert_eq!(still.recover(&levels(0.6)), levels(0.18));
        assert_eq!(still.switched_on(ID, Some(0.18)), Some(0.6));

        let mut changed = LocalVolumeMemory {
            stored,
            ..LocalVolumeMemory::default()
        };
        assert_eq!(changed.recover(&levels(0.3)), BTreeMap::new());
        assert_eq!(changed.switched_on(ID, Some(0.3)), None);
    }

    /// Killed after the found level went back and before the file said so.
    // covers: S472
    #[test]
    fn a_kill_between_the_put_back_and_its_save_makes_the_next_start_no_louder() {
        let left_by = |found: f64, remembered: f64| {
            let mut memory = LocalVolumeMemory::default();
            memory.switched_on(ID, Some(found));
            memory.reported(ID, remembered);
            LocalVolumeMemory {
                stored: memory.stored,
                ..LocalVolumeMemory::default()
            }
        };
        let mut turned_down = left_by(0.8, 0.2);
        assert_eq!(turned_down.recover(&levels(0.8)), BTreeMap::new());
        assert_eq!(turned_down.switched_on(ID, Some(0.8)), Some(0.2));

        // The louder level in the file may be older than the last one set.
        let mut turned_up = left_by(0.2, 0.8);
        assert_eq!(turned_up.recover(&levels(0.2)), BTreeMap::new());
        assert_eq!(turned_up.switched_on(ID, Some(0.2)), None);
    }

    // covers: S472
    #[test]
    fn a_file_read_late_keeps_its_own_found_level_for_a_playing_output() {
        let mut memory = LocalVolumeMemory::default();
        memory.switched_on(ID, Some(0.18));
        memory.replace(LocalVolumes {
            found: levels(0.3),
            ..LocalVolumes::default()
        });
        assert_eq!(
            memory.switched_off(ID),
            Some(0.3),
            "the level before a crash wins"
        );
    }

    #[test]
    fn stored_levels_that_are_not_numbers_go_and_the_rest_stay_within_0_to_1() {
        let stored = LocalVolumes {
            remembered: BTreeMap::from([("a".to_owned(), f64::NAN), ("b".to_owned(), 1.5)]),
            found: levels(-0.2),
            left: BTreeMap::new(),
        }
        .clamped();
        assert_eq!(stored.remembered, BTreeMap::from([("b".to_owned(), 1.0)]));
        assert_eq!(stored.found, levels(0.0));
    }
}
