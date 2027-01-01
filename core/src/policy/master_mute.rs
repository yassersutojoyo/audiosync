//! The level the master's mute brings back (S429): the master's speaker
//! button, the mute key and volume up at 0 on every host.

/// The lowest level unmuting brings back after a drag or volume down reached
/// 0: those pass every level, and one of 1 or 2 would sound muted still.
pub const UNMUTE_FLOOR: f64 = 5.0;

/// What unmuting brings back before the master was at [`UNMUTE_FLOOR`] or
/// above this run.
pub const FIRST_UNMUTE: f64 = 50.0;

/// The master under this reads, and is kept, as 0.
const MUTED_UNDER: f64 = 0.5;

/// What the master's mute remembers, fed every master move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterUnmute {
    heard: f64,
    muted_from: Option<f64>,
}

impl Default for MasterUnmute {
    fn default() -> Self {
        MasterUnmute {
            heard: FIRST_UNMUTE,
            muted_from: None,
        }
    }
}

impl MasterUnmute {
    /// The memory at launch from the saved unmute level (S489): a master that
    /// comes back at 0 unmutes to it exactly, as after a mute press.
    pub fn restored(saved: Option<f64>) -> Self {
        MasterUnmute {
            muted_from: saved.filter(|level| (MUTED_UNDER..=100.0).contains(level)),
            ..MasterUnmute::default()
        }
    }

    /// The master moved to `level`, by anything.
    pub fn moved(&mut self, level: f64) {
        if level >= MUTED_UNDER {
            self.muted_from = None;
        }
        if level >= UNMUTE_FLOOR {
            self.heard = level;
        }
    }

    /// A mute press while the master is at `level`, before it moves.
    pub fn muting(&mut self, level: f64) {
        self.moved(level);
        if level >= MUTED_UNDER {
            self.muted_from = Some(level);
        }
    }

    /// The settings were read after the launch, with `level` to unmute to
    /// (S525): nothing kept so far brings back more.
    pub fn at_most(&mut self, level: f64) {
        self.heard = self.heard.min(level);
        self.muted_from = self.muted_from.map(|kept| kept.min(level));
    }

    /// The level unmuting brings back.
    pub fn unmute_to(&self) -> f64 {
        self.muted_from.unwrap_or(self.heard)
    }
}

/// How far unmuting raises the system's volume from 0 when no level of it is
/// known.
pub const SYSTEM_UNMUTE_STEP: f64 = 3.0;

/// Whether unmuting the system's volume (S493) may bring back `level`, which
/// it reached or, with `muting`, had at a mute press that takes it to 0. The
/// host keeps the last such level of each output and of the master.
pub fn system_unmute_keeps(level: f64, muting: bool) -> bool {
    level >= if muting { MUTED_UNDER } else { UNMUTE_FLOOR }
}

/// Where unmuting takes a system volume at 0: to the last level kept of
/// `this_output`, else of the `master` on any output, else one step up.
/// Never to a level of AudioSync's own master.
pub fn system_unmute_to(this_output: Option<f64>, master: Option<f64>) -> f64 {
    this_output
        .or(master)
        .map_or(SYSTEM_UNMUTE_STEP, |level| level.min(100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: S493
    #[test]
    fn the_systems_volume_at_0_comes_back_to_a_level_of_its_own_or_one_step_up() {
        assert_eq!(system_unmute_to(Some(64.0), Some(30.0)), 64.0);
        assert_eq!(system_unmute_to(None, Some(30.0)), 30.0);
        assert_eq!(system_unmute_to(None, None), 3.0);
    }

    // covers: S493
    #[test]
    fn a_drag_to_0_keeps_no_level_under_5_and_a_mute_press_keeps_its_own() {
        assert!(system_unmute_keeps(5.0, false) && !system_unmute_keeps(4.9, false));
        assert!(system_unmute_keeps(2.0, true) && !system_unmute_keeps(0.0, true));
    }

    fn after(moves: &[f64], muted_at: Option<f64>) -> f64 {
        let mut unmute = MasterUnmute::default();
        for &level in moves {
            unmute.moved(level);
        }
        if let Some(level) = muted_at {
            unmute.muting(level);
            unmute.moved(0.0);
        }
        unmute.unmute_to()
    }

    // covers: S429
    #[test]
    fn a_mute_press_brings_back_the_exact_level() {
        assert_eq!(after(&[40.0, 3.0], Some(3.0)), 3.0);
        assert_eq!(after(&[3.0], Some(3.0)), 3.0);
        assert_eq!(after(&[], Some(72.5)), 72.5);
    }

    // covers: S429
    #[test]
    fn a_drag_or_volume_down_to_0_brings_back_the_last_level_of_5_or_more() {
        assert_eq!(after(&[72.0, 30.0, 6.0, 1.5, 0.0], None), 6.0);
        assert_eq!(after(&[8.0, 5.0, 2.0, 0.0], None), UNMUTE_FLOOR);
        assert_eq!(after(&[3.0, 0.0], None), FIRST_UNMUTE);
    }

    // covers: S429
    #[test]
    fn a_mute_press_then_a_drag_down_to_0_forgets_the_exact_level() {
        let mut unmute = MasterUnmute::default();
        unmute.moved(3.0);
        unmute.muting(3.0);
        for level in [0.0, 12.0, 2.0, 0.0] {
            unmute.moved(level);
        }
        assert_eq!(unmute.unmute_to(), 12.0);
    }

    // covers: S429
    #[test]
    fn a_fresh_start_at_0_unmutes_to_50() {
        assert_eq!(after(&[0.0], None), FIRST_UNMUTE);
        assert_eq!(after(&[0.0], Some(0.0)), FIRST_UNMUTE);
    }

    // covers: S489
    #[test]
    fn settings_read_after_the_launch_only_lower_the_unmute_level() {
        for (file, wanted) in [(27.0, 27.0), (90.0, 60.0)] {
            let mut unmute = MasterUnmute::default();
            unmute.moved(60.0);
            unmute.at_most(file);
            assert_eq!(unmute.unmute_to(), wanted);
            unmute.muting(60.0);
            unmute.at_most(file);
            unmute.moved(0.0);
            assert_eq!(unmute.unmute_to(), wanted);
        }
    }

    // covers: S489
    #[test]
    fn a_saved_unmute_level_comes_back_after_a_relaunch_at_0() {
        let mut before = MasterUnmute::default();
        before.muting(27.0);
        before.moved(0.0);
        let mut relaunched = MasterUnmute::restored(Some(before.unmute_to()));
        relaunched.moved(0.0);
        assert_eq!(relaunched.unmute_to(), 27.0);
        let mut never_saved = MasterUnmute::restored(None);
        never_saved.moved(0.0);
        assert_eq!(never_saved.unmute_to(), FIRST_UNMUTE);
    }
}
