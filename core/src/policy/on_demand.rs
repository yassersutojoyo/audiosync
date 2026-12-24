//! Speakers on demand: lasting sound in the captured source (S481), yielding
//! an AirPlay or Cast speaker another sender took (S482), and releasing them
//! all when nothing plays (S483).
//!
//! The host feeds the peak of each 100 ms window of the source, after the
//! source mix and before the equalizer and volume, and the senders' reports;
//! it carries out the [`Action`]s and shows [`Status`]. Local outputs never
//! go through here.

use std::collections::{BTreeMap, BTreeSet};

use super::Seconds;

/// The length of one window the host measures (S481).
pub const WINDOW: Seconds = 0.1;

/// A window is audible when its largest sample magnitude exceeds this,
/// -60 dBFS (S481).
pub const AUDIBLE_PEAK: f32 = 0.001;

/// Audible windows of the last [`SPAN_WINDOWS`] that make lasting sound,
/// 5.0 s of 6.0 s (S481).
pub const LASTING_WINDOWS: u32 = 50;

/// The windows lasting sound looks back over (S481).
pub const SPAN_WINDOWS: u32 = 60;

/// Seconds with no audible window that end Playing (S481).
pub const PLAYING_HOLD: Seconds = 10.0;

/// Silence before sound that makes it fresh for a waiting speaker (S482).
pub const FRESH_SILENCE: Seconds = 2.0;

/// Rounding slack for times the host sums from windows.
const SLACK: Seconds = 1e-6;

/// The idle time a new release setting starts with, in minutes (S483).
pub const DEFAULT_RELEASE_MINUTES: u32 = 15;

/// The longest idle time the setting takes, in minutes; the shortest is 1.
pub const MAX_RELEASE_MINUTES: u32 = 240;

/// Where a speaker the user switched on is (S482, S483).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    /// Its sender runs it, or retries it as usual.
    Active,
    /// The receiver closed it; the sender's evidence window runs (P249,
    /// C141). `playing`: the policy was Playing at the close, or the close
    /// was a sleep's loss; either way it is retried.
    Closed { playing: bool },
    /// Yielded to another sender since `since`: back on fresh lasting sound
    /// or the user's switch.
    Waiting { since: Seconds },
    /// Let go after the idle time: back on lasting sound, the user's switch
    /// or the setting turned off.
    Released,
}

/// What the host does for a speaker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action<K> {
    /// Start a new session, as when the user switches it on.
    Start(K),
    /// Start this member of a pair or group again and leave the others
    /// alone (AirPlay spec P181).
    Retry(K),
    /// End its session as a deselect does, keeping it switched on (P250,
    /// C142).
    Release(K),
}

/// The policy's state, one per host.
#[derive(Clone, Debug)]
pub struct OnDemand<K> {
    /// One bit per window, the newest lowest.
    windows: u64,
    playing: bool,
    last_audible: Option<Seconds>,
    /// The first window of the current run of silent windows.
    quiet_since: Option<Seconds>,
    /// The first audible window after a silence of at least
    /// [`FRESH_SILENCE`], and when that silence began.
    stretch: Option<(Seconds, Seconds)>,
    /// When the idle clock started: the last audible window of the last
    /// Playing stretch, or the policy's start (S483).
    idle_from: Seconds,
    release_minutes: Option<u32>,
    released: bool,
    speakers: BTreeMap<K, Status>,
    asleep_since: Option<Seconds>,
    /// No sound has lasted since the last wake.
    woke: bool,
    /// Speakers on at a noticed wake, each with the receivers (a pair's
    /// members, or the speaker itself) that answered or closed since: a
    /// receiver's close before its own first answer is the sleep's loss (S482).
    unproven: BTreeMap<K, BTreeSet<K>>,
    /// When each Closed speaker's receiver closed it.
    closed_at: BTreeMap<K, Seconds>,
    /// The receivers of each speaker whose evidence windows still run.
    windows_open: BTreeMap<K, BTreeSet<K>>,
    last_window: Seconds,
}

impl<K: Ord + Clone> OnDemand<K> {
    pub fn new(now: Seconds) -> OnDemand<K> {
        OnDemand {
            windows: 0,
            playing: false,
            last_audible: None,
            quiet_since: Some(now),
            stretch: None,
            idle_from: now,
            release_minutes: None,
            released: false,
            speakers: BTreeMap::new(),
            asleep_since: None,
            woke: false,
            unproven: BTreeMap::new(),
            closed_at: BTreeMap::new(),
            windows_open: BTreeMap::new(),
            last_window: now,
        }
    }

    /// Playing (S481).
    pub fn playing(&self) -> bool {
        self.playing
    }

    /// Awake and Playing by sound that has lasted since the last wake: an
    /// outage then relaunches a Cast session, and otherwise ends it (C141).
    pub fn playing_since_wake(&self) -> bool {
        self.playing && !self.woke && self.asleep_since.is_none()
    }

    pub fn status(&self, key: &K) -> Option<Status> {
        self.speakers.get(key).copied()
    }

    fn lasting(&self) -> bool {
        let span = self.windows & ((1u64 << SPAN_WINDOWS) - 1);
        span.count_ones() >= LASTING_WINDOWS
    }

    /// The user switched the speaker on or picked it again: the host starts
    /// it itself (S482, S483).
    pub fn switched_on(&mut self, key: K) {
        self.unproven.remove(&key);
        self.windows_open.remove(&key);
        // It gets its own idle time after a release (S483).
        if self.released {
            self.released = false;
            self.idle_from = self.last_window;
        }
        self.speakers.insert(key, Status::Active);
    }

    /// The speakers it holds, in key order.
    pub fn switched_on_keys(&self) -> Vec<K> {
        self.speakers.keys().cloned().collect()
    }

    pub fn switched_off(&mut self, key: &K) {
        self.unproven.remove(key);
        self.closed_at.remove(key);
        self.windows_open.remove(key);
        self.speakers.remove(key);
    }

    /// A browse found the Cast speaker held as `from` under its own ID `to`
    /// (C18): it keeps its state there (S482).
    pub fn identified(&mut self, from: &K, to: K) {
        if let Some(status) = self.speakers.remove(from) {
            self.speakers.insert(to, status);
        }
    }

    /// The host's sleep notice (`true`) or a wake (S412). A close while
    /// asleep, or after a noticed wake before the receiver answered, is the
    /// sleep's loss (S482); a wake without a notice holds nothing. The sleep
    /// is no idle time (S483) and no silence (S481, S482), on a clock that
    /// counts it too.
    pub fn set_asleep(&mut self, asleep: bool, now: Seconds) {
        if asleep {
            self.asleep_since.get_or_insert(now);
            return;
        }
        let noticed = self.asleep_since.take();
        // Unnoticed, or noticed only with the wake, it slept at most since the
        // last window.
        let from = noticed.map_or(self.last_window, |at| at.min(self.last_window));
        let slept = (now - from).max(0.0);
        self.idle_from = (self.idle_from + slept).min(now);
        if self.playing {
            self.last_audible = self.last_audible.map(|at| (at + slept).min(now));
        }
        self.quiet_since = self.quiet_since.map(|at| (at + slept).min(now));
        self.windows = 0;
        self.woke = true;
        if noticed.is_some() {
            self.unproven = self
                .speakers
                .keys()
                .map(|key| (key.clone(), BTreeSet::new()))
                .collect();
        }
    }

    /// Whether `member` of `key` had neither answered nor closed since the
    /// noticed wake; it has from now on.
    fn unproven_until_now(&mut self, key: &K, member: &K) -> bool {
        self.unproven
            .get_mut(key)
            .is_some_and(|settled| settled.insert(member.clone()))
    }

    /// The receiver `member` of `key`, `key` itself for a single speaker,
    /// answered the sender (S482).
    pub fn answered(&mut self, key: &K, member: &K) {
        self.unproven_until_now(key, member);
    }

    /// The sender reports the receiver `member` of `key`, `key` itself for
    /// a single speaker, closed the connection (P249, C141).
    pub fn closed_by_receiver(&mut self, key: &K, member: &K) {
        let sleep_loss = self.asleep_since.is_some() || self.unproven_until_now(key, member);
        // A pair's later member close never lowers what an earlier one found.
        let retried = matches!(
            self.speakers.get(key),
            Some(Status::Closed { playing: true })
        );
        let playing = self.playing || sleep_loss || retried;
        self.closed_at.insert(key.clone(), self.last_window);
        if let Some(status) = self.speakers.get_mut(key) {
            *status = Status::Closed { playing };
            let open = self.windows_open.entry(key.clone()).or_default();
            open.insert(member.clone());
        }
    }

    /// The sender reports another sender has it (P249, C141).
    pub fn taken(&mut self, key: &K, now: Seconds) {
        if let Some(status) = self.speakers.get_mut(key) {
            *status = Status::Waiting { since: now };
        }
    }

    /// The Cast sender launched nothing after an outage while Quiet (C80,
    /// C141): it waits for sound. Any lasting sound starts it, also sound
    /// that began before this end (S482).
    pub fn quiet_end(&mut self, key: &K) {
        self.taken(key, Seconds::NEG_INFINITY);
    }

    /// The evidence window of the receiver `member` of `key`, `key` itself
    /// for a single speaker, ended with no evidence: closed while Quiet the
    /// speaker waits, while Playing that receiver starts again, and so does a
    /// pair's member once anything sounded since the close while its partner
    /// still plays (`partner_plays`, S482). A report with no close before it
    /// changes nothing.
    pub fn no_evidence(
        &mut self,
        key: &K,
        member: &K,
        partner_plays: bool,
        now: Seconds,
    ) -> Option<Action<K>> {
        let open = self.windows_open.get_mut(key)?.remove(member);
        let status = self.speakers.get_mut(key)?;
        let heard = partner_plays && self.last_audible > self.closed_at.get(key).copied();
        match *status {
            Status::Closed { playing: false } if !heard => {
                let since = self.closed_at.remove(key).unwrap_or(now);
                *status = Status::Waiting { since };
                Some(Action::Release(key.clone()))
            }
            // Active when another member's window ended first.
            Status::Closed { .. } | Status::Active if open => {
                *status = Status::Active;
                Some(if member == key {
                    Action::Start(key.clone())
                } else {
                    Action::Retry(member.clone())
                })
            }
            _ => None,
        }
    }

    /// The idle time the release waits, `None` while it is off (S483).
    pub fn release_minutes(&self) -> Option<u32> {
        self.release_minutes
    }

    /// Turns the idle release on with `minutes`, or off with `None` (S483).
    /// Off brings released speakers back at once.
    pub fn set_release(&mut self, minutes: Option<u32>, now: Seconds) -> Vec<Action<K>> {
        self.release_minutes = minutes;
        if minutes.is_none() {
            return self.come_back(|status| matches!(status, Status::Released));
        }
        self.check_idle(now)
    }

    /// `count` windows up to `now` sharing one `peak`, for a host that
    /// measures less often than once a window (S481).
    pub fn windows(&mut self, peak: f32, count: u32, now: Seconds) -> Vec<Action<K>> {
        // After silence the sound may have begun at the span's very end.
        let onset = self.windows & 1 == 0;
        let mut actions = Vec::new();
        for n in (0..count.min(100)).rev() {
            let peak = if onset && n > 0 { 0.0 } else { peak };
            actions.extend(self.window(peak, now - f64::from(n) * WINDOW));
        }
        actions
    }

    /// One window of the source: its largest sample magnitude, measured
    /// at `now` (S481).
    pub fn window(&mut self, peak: f32, now: Seconds) -> Vec<Action<K>> {
        let audible = peak > AUDIBLE_PEAK;
        self.last_window = now;
        self.windows = (self.windows << 1) | u64::from(audible);
        if audible {
            if let Some(quiet) = self.quiet_since.take()
                && (self.stretch.is_none() || now - quiet >= FRESH_SILENCE - SLACK)
            {
                self.stretch = Some((now, quiet));
            }
            self.last_audible = Some(now);
        } else if self.quiet_since.is_none() {
            self.quiet_since = Some(now);
        }
        let lasting = self.lasting();
        if lasting {
            self.playing = true;
            self.woke = false;
        } else if self.playing
            && self
                .last_audible
                .is_none_or(|at| now - at >= PLAYING_HOLD - SLACK)
        {
            self.playing = false;
        }
        if self.playing && audible {
            self.idle_from = now;
        }
        let mut actions = Vec::new();
        if lasting {
            let stretch = self.stretch;
            let awake = self.asleep_since.is_none();
            let fresh = move |status: &Status| match (*status, stretch) {
                (Status::Released, _) => true,
                (Status::Waiting { since }, _) if since == Seconds::NEG_INFINITY => awake,
                (Status::Waiting { since }, Some((onset, quiet))) => {
                    onset - quiet.max(since) >= FRESH_SILENCE - SLACK
                }
                _ => false,
            };
            actions = self.come_back(fresh);
            self.released = false;
        }
        actions.extend(self.check_idle(now));
        actions
    }

    fn come_back(&mut self, back: impl Fn(&Status) -> bool) -> Vec<Action<K>> {
        let mut actions = Vec::new();
        for (key, status) in &mut self.speakers {
            if back(status) {
                *status = Status::Active;
                actions.push(Action::Start(key.clone()));
            }
        }
        if !self
            .speakers
            .values()
            .any(|s| matches!(s, Status::Released))
        {
            self.released = false;
        }
        actions
    }

    fn check_idle(&mut self, now: Seconds) -> Vec<Action<K>> {
        let Some(minutes) = self.release_minutes else {
            return Vec::new();
        };
        if self.playing
            || self.released
            || self.asleep_since.is_some()
            || self.windows & 1 == 1
            || now - self.idle_from < f64::from(minutes) * 60.0 - SLACK
        {
            return Vec::new();
        }
        self.released = true;
        let mut actions = Vec::new();
        for (key, status) in &mut self.speakers {
            if !matches!(status, Status::Released | Status::Waiting { .. }) {
                *status = Status::Released;
                actions.push(Action::Release(key.clone()));
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: f32 = 0.1;
    const QUIET: f32 = 0.0005;

    /// Feeds `seconds` of windows at `peak` from `*now`.
    fn feed(
        policy: &mut OnDemand<&'static str>,
        now: &mut Seconds,
        seconds: Seconds,
        peak: f32,
    ) -> Vec<Action<&'static str>> {
        let mut actions = Vec::new();
        let count = (seconds / WINDOW).round() as u32;
        for _ in 0..count {
            *now += WINDOW;
            actions.extend(policy.window(peak, *now));
        }
        actions
    }

    // covers: S482, S483
    #[test]
    fn a_cast_speaker_a_browse_finds_keeps_its_state_under_its_id() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.set_release(Some(1), now);
        policy.switched_on("typed");
        feed(&mut policy, &mut now, 61.0, QUIET);
        assert_eq!(policy.status(&"typed"), Some(Status::Released));
        policy.identified(&"typed", "id");
        assert_eq!(policy.switched_on_keys(), ["id"]);
        assert_eq!(policy.status(&"id"), Some(Status::Released));
        assert_eq!(
            feed(&mut policy, &mut now, 5.0, LOUD),
            [Action::Start("id")]
        );

        // After a wake it still waits for sound that began before its session ended.
        policy.set_asleep(true, now);
        policy.set_asleep(false, now);
        policy.quiet_end(&"id");
        policy.identified(&"id", "other");
        let since = Seconds::NEG_INFINITY;
        assert_eq!(policy.status(&"other"), Some(Status::Waiting { since }));
        policy.identified(&"id", "gone");
        assert_eq!(policy.switched_on_keys(), ["other"], "not held");
    }

    // covers: S481
    #[test]
    fn five_seconds_of_six_make_lasting_sound_and_ten_quiet_seconds_end_it() {
        let mut now = 0.0;
        let mut policy = OnDemand::<&str>::new(now);
        feed(&mut policy, &mut now, 4.9, LOUD);
        assert!(!policy.playing());
        feed(&mut policy, &mut now, 0.1, LOUD);
        assert!(policy.playing());
        feed(&mut policy, &mut now, 9.9, QUIET);
        assert!(policy.playing());
        feed(&mut policy, &mut now, 0.1, 0.0);
        assert!(!policy.playing());
        // Gaps of 1 s in every 6 s still add up.
        let mut policy = OnDemand::<&str>::new(0.0);
        let mut now = 0.0;
        for _ in 0..2 {
            feed(&mut policy, &mut now, 2.5, LOUD);
            feed(&mut policy, &mut now, 0.5, 0.0);
        }
        feed(&mut policy, &mut now, 0.1, LOUD);
        assert!(policy.playing());
    }

    // A 2.11 s notification, the longest Windows ships, and one every few
    // seconds never make lasting sound.
    // covers: S481
    #[test]
    fn notifications_never_make_lasting_sound() {
        let mut now = 0.0;
        let mut policy = OnDemand::<&str>::new(now);
        for _ in 0..20 {
            feed(&mut policy, &mut now, 2.2, LOUD);
            feed(&mut policy, &mut now, 1.5, 0.0);
            assert!(!policy.playing());
        }
    }

    // covers: S482
    #[test]
    fn a_taken_speaker_waits_for_fresh_lasting_sound() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        policy.switched_on("kitchen");
        // T13: sound runs through the takeover with gaps under 2 s.
        feed(&mut policy, &mut now, 8.0, LOUD);
        policy.taken(&"tv", now);
        for _ in 0..10 {
            assert_eq!(feed(&mut policy, &mut now, 5.0, LOUD), []);
            assert_eq!(feed(&mut policy, &mut now, 1.5, 0.0), []);
        }
        assert!(matches!(policy.status(&"tv"), Some(Status::Waiting { .. })));
        assert_eq!(policy.status(&"kitchen"), Some(Status::Active));
        // T11: a notification after silence brings nothing back.
        feed(&mut policy, &mut now, 3.0, 0.0);
        assert_eq!(feed(&mut policy, &mut now, 2.1, LOUD), []);
        // T12: 3 s of silence, then 5 s of sound: one start.
        feed(&mut policy, &mut now, 3.0, 0.0);
        assert_eq!(feed(&mut policy, &mut now, 4.9, LOUD), []);
        assert_eq!(
            feed(&mut policy, &mut now, 0.1, LOUD),
            [Action::Start("tv")]
        );
        assert_eq!(policy.status(&"tv"), Some(Status::Active));
        assert_eq!(feed(&mut policy, &mut now, 30.0, LOUD), []);
    }

    // A silence that began before the takeover counts only from it.
    // covers: S482
    #[test]
    fn only_silence_after_the_takeover_makes_sound_fresh() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 30.0, 0.0);
        policy.taken(&"tv", now);
        feed(&mut policy, &mut now, 1.0, 0.0);
        assert_eq!(feed(&mut policy, &mut now, 10.0, LOUD), []);
        let mut policy = OnDemand::new(0.0);
        let mut now = 0.0;
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 30.0, 0.0);
        policy.taken(&"tv", now);
        feed(&mut policy, &mut now, 2.0, 0.0);
        assert_eq!(
            feed(&mut policy, &mut now, 5.0, LOUD),
            [Action::Start("tv")]
        );
    }

    // T4q, T4p: no evidence after a close while Quiet waits; while Playing
    // the sender retries.
    // covers: S482
    #[test]
    fn a_close_with_no_evidence_waits_when_quiet_and_retries_when_playing() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        policy.closed_by_receiver(&"tv", &"tv");
        feed(&mut policy, &mut now, 10.0, 0.0);
        assert_eq!(
            policy.no_evidence(&"tv", &"tv", false, now),
            Some(Action::Release("tv"))
        );
        assert!(matches!(policy.status(&"tv"), Some(Status::Waiting { .. })));
        feed(&mut policy, &mut now, 2.0, 0.0);
        feed(&mut policy, &mut now, 6.0, LOUD);
        assert_eq!(policy.status(&"tv"), Some(Status::Active));
        policy.closed_by_receiver(&"tv", &"tv");
        assert_eq!(policy.status(&"tv"), Some(Status::Closed { playing: true }));
        feed(&mut policy, &mut now, 10.0, LOUD);
        assert_eq!(
            policy.no_evidence(&"tv", &"tv", false, now),
            Some(Action::Start("tv"))
        );
        policy.taken(&"tv", now);
        policy.switched_on("tv");
        assert_eq!(policy.status(&"tv"), Some(Status::Active));
    }

    // A pair's members close at different times: each end of a window starts
    // that member alone, once; a takeover lets the whole pair go.
    // covers: S482
    #[test]
    fn a_pair_member_is_started_again_alone_when_its_own_window_ends() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("pair");
        feed(&mut policy, &mut now, 6.0, LOUD);
        policy.closed_by_receiver(&"pair", &"left");
        feed(&mut policy, &mut now, 5.0, LOUD);
        policy.closed_by_receiver(&"pair", &"right");
        feed(&mut policy, &mut now, 5.0, LOUD);
        let mut ends = |member, now| policy.no_evidence(&"pair", &member, false, now);
        assert_eq!(ends("left", now), Some(Action::Retry("left")));
        assert_eq!(ends("left", now), None);
        assert_eq!(ends("right", now), Some(Action::Retry("right")));
        assert_eq!(policy.status(&"pair"), Some(Status::Active));

        policy.closed_by_receiver(&"pair", &"left");
        policy.taken(&"pair", now);
        assert_eq!(policy.no_evidence(&"pair", &"left", true, now), None);
        assert!(matches!(
            policy.status(&"pair"),
            Some(Status::Waiting { .. })
        ));
    }

    // Left closes while nothing plays and music starts inside its window: Right
    // plays the song, so only Left is started again when the window ends,
    // however soon after the close it began. Sound from before the close alone,
    // or sound no other member plays, lets the pair go.
    // covers: S482
    #[test]
    fn a_pair_member_closed_while_quiet_is_started_alone_once_anything_sounds() {
        for (quiet, sound) in [(0.0, 10.0), (1.0, 9.0), (3.0, 7.0), (9.9, 0.1)] {
            let mut now = 0.0;
            let mut policy = OnDemand::new(now);
            policy.switched_on("pair");
            feed(&mut policy, &mut now, 20.0, 0.0);
            policy.closed_by_receiver(&"pair", &"left");
            feed(&mut policy, &mut now, quiet, 0.0);
            assert_eq!(feed(&mut policy, &mut now, sound, LOUD), []);
            assert_eq!(
                policy.no_evidence(&"pair", &"left", true, now),
                Some(Action::Retry("left")),
                "music {quiet} s after the close"
            );
            assert_eq!(policy.status(&"pair"), Some(Status::Active));
        }
        for (sound, partner_plays) in [(0.0, true), (0.3, false)] {
            let mut now = 0.0;
            let mut policy = OnDemand::new(now);
            policy.switched_on("pair");
            feed(&mut policy, &mut now, 2.0, LOUD);
            policy.closed_by_receiver(&"pair", &"left");
            feed(&mut policy, &mut now, sound, LOUD);
            feed(&mut policy, &mut now, 9.0, 0.0);
            assert_eq!(
                policy.no_evidence(&"pair", &"left", partner_plays, now),
                Some(Action::Release("pair"))
            );
        }
    }

    // After a noticed wake each member of a pair is proven by its own answer
    // only: the other member's close is the sleep's loss, its own close after
    // its answer is not.
    // covers: S482
    #[test]
    fn a_pair_member_is_proven_after_a_wake_only_by_its_own_answer() {
        let mut policy = OnDemand::new(0.0);
        policy.switched_on("pair");
        policy.set_asleep(true, 1.0);
        policy.set_asleep(false, 2.0);
        policy.answered(&"pair", &"left");
        policy.closed_by_receiver(&"pair", &"right");
        assert_eq!(
            policy.status(&"pair"),
            Some(Status::Closed { playing: true })
        );
        assert_eq!(
            policy.no_evidence(&"pair", &"right", true, 3.0),
            Some(Action::Retry("right"))
        );

        policy.set_asleep(true, 4.0);
        policy.set_asleep(false, 5.0);
        policy.answered(&"pair", &"left");
        policy.closed_by_receiver(&"pair", &"left");
        assert_eq!(
            policy.status(&"pair"),
            Some(Status::Closed { playing: false })
        );
        assert_eq!(
            policy.no_evidence(&"pair", &"left", true, 6.0),
            Some(Action::Release("pair"))
        );
        assert!(matches!(
            policy.status(&"pair"),
            Some(Status::Waiting { .. })
        ));
    }

    // A TV found idle after a wake may show another input, so with nothing
    // playing it is left alone until sound lasts.
    // covers: S482
    #[test]
    fn a_cast_speaker_that_ends_quiet_after_a_wake_waits_for_lasting_sound() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 30.0, 0.0);
        policy.set_asleep(true, now);
        now += 3600.0;
        policy.set_asleep(false, now);
        feed(&mut policy, &mut now, 3.0, 0.0);
        policy.quiet_end(&"tv");
        assert!(matches!(policy.status(&"tv"), Some(Status::Waiting { .. })));
        assert_eq!(feed(&mut policy, &mut now, 60.0, 0.0), []);
        assert_eq!(feed(&mut policy, &mut now, 2.1, LOUD), []);
        feed(&mut policy, &mut now, 3.0, 0.0);
        assert_eq!(
            feed(&mut policy, &mut now, 5.0, LOUD),
            [Action::Start("tv")]
        );
        assert_eq!(feed(&mut policy, &mut now, 30.0, LOUD), []);
    }

    // Music that plays on after a sleep reads as Quiet until the capture is
    // back and the sound has lasted. A TV found idle in between starts then,
    // though that sound began before its session ended.
    // covers: S482
    #[test]
    fn music_that_plays_on_after_a_wake_starts_a_cast_speaker_that_ended_quiet() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 8.0, LOUD);
        policy.set_asleep(true, now);
        now += 3600.0;
        policy.set_asleep(false, now);
        feed(&mut policy, &mut now, 10.0, 0.0);
        assert!(!policy.playing());
        feed(&mut policy, &mut now, 3.0, LOUD);
        policy.quiet_end(&"tv");
        assert!(matches!(policy.status(&"tv"), Some(Status::Waiting { .. })));
        assert_eq!(feed(&mut policy, &mut now, 1.9, LOUD), []);
        assert_eq!(
            feed(&mut policy, &mut now, 0.1, LOUD),
            [Action::Start("tv")]
        );
    }

    // The computer's own network comes back just as the user starts the music:
    // the start that waited for it ends quiet, since that sound has not
    // lasted yet, and the TV plays once it has.
    // covers: S482
    #[test]
    fn music_that_began_just_before_a_quiet_end_starts_the_tv_once_it_has_lasted() {
        for began in [0.5, 3.0, 4.5] {
            let mut now = 0.0;
            let mut policy = OnDemand::new(now);
            policy.switched_on("tv");
            feed(&mut policy, &mut now, 30.0, 0.0);
            feed(&mut policy, &mut now, began, LOUD);
            policy.quiet_end(&"tv");
            assert_eq!(feed(&mut policy, &mut now, 4.9 - began, LOUD), []);
            assert_eq!(
                feed(&mut policy, &mut now, 0.1, LOUD),
                [Action::Start("tv")],
                "it began {began} s before the end"
            );
        }
    }

    /// When the host hears of a sleep. Late, with the wake: Windows slept
    /// before the next poll.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Notice {
        InTime,
        Late,
        Missed,
    }

    /// Each way a host wakes, and whether the clock counts the sleep, as
    /// Windows' does.
    const WAKES: [(Notice, bool); 5] = [
        (Notice::InTime, true),
        (Notice::InTime, false),
        (Notice::Missed, true),
        (Notice::Missed, false),
        (Notice::Late, true),
    ];

    /// The host sleeps an hour and wakes.
    fn sleep_and_wake(
        policy: &mut OnDemand<&'static str>,
        now: &mut Seconds,
        notice: Notice,
        counts: bool,
    ) {
        if notice == Notice::InTime {
            policy.set_asleep(true, *now);
        }
        if counts {
            *now += 3600.0;
        }
        if notice == Notice::Late {
            policy.set_asleep(true, *now);
        }
        policy.set_asleep(false, *now);
    }

    /// Music plays for 8 s, the host sleeps, and the first reading after the
    /// wake still holds the peak from before it.
    fn wake_with_old_sound(notice: Notice, counts: bool) -> (OnDemand<&'static str>, Seconds) {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 8.0, LOUD);
        sleep_and_wake(&mut policy, &mut now, notice, counts);
        now += 0.5;
        assert_eq!(policy.windows(LOUD, 5, now), []);
        (policy, now)
    }

    // The TV dropped the app over the sleep. The peak from before it is no
    // sound of now: silence starts nothing, and music that goes on starts the
    // TV as soon as it has lasted.
    // covers: S481, S482
    #[test]
    fn a_loud_first_reading_after_a_wake_starts_a_tv_only_when_the_music_goes_on() {
        for (notice, counts) in WAKES {
            let (mut policy, mut now) = wake_with_old_sound(notice, counts);
            policy.quiet_end(&"tv");
            assert_eq!(feed(&mut policy, &mut now, 60.0, 0.0), []);

            let (mut policy, mut now) = wake_with_old_sound(notice, counts);
            policy.quiet_end(&"tv");
            assert_eq!(feed(&mut policy, &mut now, 4.8, LOUD), []);
            assert_eq!(
                feed(&mut policy, &mut now, 0.1, LOUD),
                [Action::Start("tv")],
                "notice {notice:?}, a clock that counts the sleep {counts}"
            );
            assert_eq!(feed(&mut policy, &mut now, 30.0, LOUD), []);
        }
    }

    // The Mac hears of a session's end up to half a second late: sound that
    // reached its 5 s meanwhile starts the TV at once.
    // covers: S482
    #[test]
    fn a_quiet_end_heard_once_the_music_has_lasted_starts_the_tv() {
        let (mut policy, mut now) = wake_with_old_sound(Notice::InTime, false);
        assert_eq!(feed(&mut policy, &mut now, 5.2, LOUD), []);
        assert!(policy.playing());
        policy.quiet_end(&"tv");
        assert_eq!(
            feed(&mut policy, &mut now, 0.1, LOUD),
            [Action::Start("tv")]
        );
    }

    // The TV goes while the computer falls asleep with music on: no start
    // before the wake.
    // covers: S482
    #[test]
    fn a_tv_lost_on_the_way_to_sleep_starts_after_the_wake_only() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        feed(&mut policy, &mut now, 8.0, LOUD);
        policy.set_asleep(true, now);
        policy.quiet_end(&"tv");
        assert_eq!(feed(&mut policy, &mut now, 3.0, LOUD), []);
        policy.set_asleep(false, now);
        assert_eq!(feed(&mut policy, &mut now, 4.9, LOUD), []);
        assert_eq!(
            feed(&mut policy, &mut now, 0.1, LOUD),
            [Action::Start("tv")]
        );
    }

    // An AirPlay receiver's close right after a wake with music on is no
    // yield, on a clock that counts the sleep too.
    // covers: S481, S482
    #[test]
    fn music_over_a_wake_keeps_an_airplay_speaker_playing() {
        for (notice, counts) in WAKES {
            let (mut policy, mut now) = wake_with_old_sound(notice, counts);
            policy.answered(&"tv", &"tv");
            feed(&mut policy, &mut now, 1.0, LOUD);
            policy.closed_by_receiver(&"tv", &"tv");
            assert_eq!(
                policy.status(&"tv"),
                Some(Status::Closed { playing: true }),
                "notice {notice:?}, a clock that counts the sleep {counts}"
            );
        }
    }

    // Somebody took the TV while a song played. The song pauses 1 s before the
    // sleep and goes on half a second after the wake: the sleep makes that
    // pause no longer, so the TV isn't asked.
    // covers: S482
    #[test]
    fn a_sleep_adds_nothing_to_a_pause_just_before_it() {
        for (notice, counts) in WAKES {
            let mut now = 0.0;
            let mut policy = OnDemand::new(now);
            policy.switched_on("tv");
            feed(&mut policy, &mut now, 8.0, LOUD);
            policy.taken(&"tv", now);
            feed(&mut policy, &mut now, 2.0, LOUD);
            feed(&mut policy, &mut now, 1.0, 0.0);
            sleep_and_wake(&mut policy, &mut now, notice, counts);
            feed(&mut policy, &mut now, 0.5, 0.0);
            assert_eq!(
                feed(&mut policy, &mut now, 30.0, LOUD),
                [],
                "notice {notice:?}, a clock that counts the sleep {counts}"
            );
        }
    }

    // T14, T15: blips don't reset the idle clock; the release comes on time,
    // a blip brings nothing back, lasting sound brings every speaker back.
    // covers: S483
    #[test]
    fn speakers_are_released_after_the_idle_time_and_come_back_together() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        policy.switched_on("kitchen");
        assert_eq!(policy.set_release(Some(DEFAULT_RELEASE_MINUTES), now), []);
        feed(&mut policy, &mut now, 10.0, LOUD);
        let last_sound = now;
        let mut released = Vec::new();
        while released.is_empty() {
            released = feed(&mut policy, &mut now, 58.0, 0.0);
            released.extend(feed(&mut policy, &mut now, 2.0, LOUD));
        }
        assert_eq!(
            released,
            [Action::Release("kitchen"), Action::Release("tv")]
        );
        // A blip at the idle time's end holds the release to its last window.
        assert!(
            now - last_sound >= 900.0 && now - last_sound < 961.0,
            "{}",
            now - last_sound
        );
        assert_eq!(policy.status(&"tv"), Some(Status::Released));
        assert_eq!(feed(&mut policy, &mut now, 2.0, LOUD), []);
        feed(&mut policy, &mut now, 1.0, 0.0);
        assert_eq!(
            feed(&mut policy, &mut now, 5.0, LOUD),
            [Action::Start("kitchen"), Action::Start("tv")]
        );
        assert_eq!(feed(&mut policy, &mut now, 100.0, 0.0), []);
    }

    // Off by default; turning it off brings released speakers back at once.
    // covers: S483
    #[test]
    fn the_release_is_off_by_default_and_turning_it_off_restarts_released_speakers() {
        let mut now = 0.0;
        let mut policy = OnDemand::new(now);
        policy.switched_on("tv");
        assert_eq!(feed(&mut policy, &mut now, 3600.0, 0.0), []);
        assert_eq!(policy.set_release(Some(1), now), [Action::Release("tv")]);
        assert_eq!(policy.set_release(None, now), [Action::Start("tv")]);
        assert_eq!(policy.status(&"tv"), Some(Status::Active));
    }
}
