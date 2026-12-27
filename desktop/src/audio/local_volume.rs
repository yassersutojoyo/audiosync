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

/// The stored levels and the outputs playing through AudioSync now.
#[derive(Debug, Default)]
pub struct LocalVolumeMemory {
    pub stored: LocalVolumes,
    playing: BTreeSet<String>,
    /// Outputs whose level couldn't be read at a start that hasn't worked yet.
    unread: BTreeSet<String>,
    /// The outputs the original sound still plays on: the level to set once
    /// it is off, the one the output reads until then and its found one
    /// (S524).
    waiting: BTreeMap<String, (f64, f64, f64)>,
    /// The outputs whose level AudioSync set since they started playing.
    written: BTreeSet<String>,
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
        for (id, (_, current, found)) in &mut self.waiting {
            let crashed = self.stored.found.remove(id);
            let left = self.stored.remembered.get(id);
            if let Some(level) = crashed
                && left.is_some_and(|left| (left - *current).abs() < SAME)
            {
                *found = level;
            }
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
        self.written.remove(id);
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
            Some(&level) if unchanged => {
                let level = ((level - current).abs() >= SAME).then_some(level)?;
                self.written.insert(id.to_owned());
                Some(level)
            }
            _ => {
                stored.remembered.insert(id.to_owned(), current);
                None
            }
        }
    }

    /// [`Self::switched_on`] for an output the original sound still plays
    /// on: the level to set waits. Nothing is owed to it meanwhile, so a kill
    /// leaves the remembered level as it is.
    pub fn waits(&mut self, id: &str, current: Option<f64>) {
        if self.playing.contains(id) {
            return;
        }
        let level = self.switched_on(id, current);
        if let Some(current) = current {
            let found = self.stored.found.remove(id).unwrap_or(current);
            let level = level.unwrap_or(current);
            self.written.remove(id);
            self.waiting.insert(id.to_owned(), (level, current, found));
        }
    }

    pub fn waiting(&self) -> impl Iterator<Item = &String> {
        self.waiting.keys()
    }

    /// The original sound is off output `id`: returns the level to set,
    /// `None` when it has it already.
    pub fn take_waiting(&mut self, id: &str) -> Option<f64> {
        let (level, current, found) = self.waiting.remove(id)?;
        self.stored.found.insert(id.to_owned(), found);
        let level = ((level - current).abs() >= SAME).then_some(level)?;
        self.written.insert(id.to_owned());
        Some(level)
    }

    /// Output `from` is listed under the new ID `to` (S384), whose level
    /// reads `current`: its remembered level follows, never louder than that,
    /// since the user may have turned it down since; a found level owed to
    /// `from` stays stored under it.
    pub fn moved(&mut self, from: &str, to: &str, current: Option<f64>) {
        self.stored.left.remove(from);
        self.waiting.remove(from);
        if let Some(level) = self.stored.remembered.remove(from) {
            let level = current.map_or(level, |current| level.min(current));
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
        self.stored.found.remove(id);
    }

    /// Output `id`'s own volume is the master now (S494): it is neither set
    /// nor put back.
    pub fn master_takes(&mut self, id: &str) {
        self.unread.remove(id);
        self.waiting.remove(id);
        self.playing.remove(id);
        self.stored.found.remove(id);
        self.stored.left.remove(id);
    }

    /// The device reports `level`: while the output plays, that is the
    /// level to remember. While the original sound plays there it is the
    /// user's own, so the one to put back too, once it moved (S524).
    pub fn reported(&mut self, id: &str, level: f64) {
        if let Some(waiting) = self.waiting.get_mut(id) {
            if (waiting.1 - level).abs() >= SAME {
                *waiting = (level, level, level);
                self.stored.remembered.insert(id.to_owned(), level);
            }
            return;
        }
        if self.playing.contains(id) && self.stored.found.contains_key(id) {
            self.stored.remembered.insert(id.to_owned(), level);
        }
    }

    /// The user set `level` on the output's System slider: remembered
    /// whether or not it plays. Off, the level the endpoint `reads` then
    /// counts as the one AudioSync left, so a later change in Windows wins.
    pub fn chosen(&mut self, id: &str, level: f64, reads: Option<f64>) {
        self.stored.remembered.insert(id.to_owned(), level);
        if let Some(waiting) = self.waiting.get_mut(id) {
            *waiting = (level, level, level);
        }
        if !self.playing.contains(id) {
            match reads {
                Some(reads) => self.stored.left.insert(id.to_owned(), reads),
                None => self.stored.left.remove(id),
            };
        }
    }

    /// Output `id`, which `reads` this level, is asked to stop, and its
    /// put-back comes once no output fades. With the level as found and
    /// nothing written there is none: a move during the fade is the user's.
    pub fn stopping(&mut self, id: &str, reads: f64) {
        let waiting = self.waiting.get(id).map(|&(_, _, found)| found);
        let found = waiting.or_else(|| self.stored.found.get(id).copied());
        if !self.written.contains(id) && found.is_some_and(|found| (found - reads).abs() < SAME) {
            self.switched_off(id);
        }
    }

    /// Output `id` stopped playing: returns the level to put back, `None`
    /// to leave it.
    pub fn switched_off(&mut self, id: &str) -> Option<f64> {
        self.unread.remove(id);
        self.take_waiting(id);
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
    /// changed in Windows since keeps it; one not read waits.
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
                stored.left.insert(id.clone(), now);
                stored.remembered.insert(id, now);
            }
        }
        back
    }

    /// [`Self::recover`] once the user has had the computer for a while: only
    /// a found level below the remembered one, which the output still reads,
    /// goes back; the others stay owed.
    pub fn recover_lower(&mut self, current: &BTreeMap<String, f64>) -> BTreeMap<String, f64> {
        let stored = &mut self.stored;
        let mut back = stored.found.clone();
        back.retain(|id, level| {
            let untouched = current.get(id).is_some_and(|now| {
                let kept = stored.remembered.get(id);
                *level < *now - SAME && kept.is_some_and(|kept| (kept - now).abs() < SAME)
            });
            untouched && !self.playing.contains(id)
        });
        for (id, level) in &back {
            stored.found.remove(id);
            stored.left.insert(id.clone(), *level);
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
