fn lets_time_pass(backend: &mut MockBackend) {
    for _ in 0..10 {
        backend.poll();
    }
    all_show(backend);
    backend.poll();
}

fn heard_db(backend: &mut MockBackend, id: &str) -> f64 {
    let own = if id == DESK {
        0.0
    } else {
        let (level, muted) = volume(backend, id);
        if muted {
            return f64::NEG_INFINITY;
        }
        position_db(f64::from(level) * 100.0)
    };
    let straight = backend
        .outputs()
        .into_iter()
        .any(|output| output.id == id && output.plays_original);
    let gain = if straight {
        1.0
    } else {
        gain_of(backend, id).unwrap_or(0.0)
    };
    own + 20.0 * f64::from(gain).log10()
}

fn audible(db: f64) -> f64 {
    if db.is_finite() { db.max(-65.25) } else { db }
}

/// Speakers and headphones that both play while the default output moves
/// between them in random order, with the level each was given by its user.
struct Rounds {
    backend: MockBackend,
    stand_in: Option<(Shared<Fake>, Shared<Store>)>,
    random: Random,
    source: SourceId,
    untagged: bool,
    late: bool,
    streams: bool,
    default: &'static str,
    unplugged: bool,
    /// The level the user has each output at, in dB, whatever Master says.
    chosen: BTreeMap<&'static str, f64>,
    /// The outputs the user muted.
    muted: std::collections::BTreeSet<&'static str>,
    /// The desk's gain as each output that was the default was left, or was
    /// given a level of its own since.
    desk: BTreeMap<&'static str, f64>,
    /// The outputs that were the default of a stream.
    masters: std::collections::BTreeSet<&'static str>,
    /// The default output from this step on whose level from before says nothing of the one it gets.
    newcomer: Option<&'static str>,
    /// The output whose level is read again once every write shows: the new
    /// default for its fold, or after a start one that never was the default,
    /// for the level remembered for it (S472, whose own races aren't counted here).
    folds: Option<&'static str>,
    /// Raised or unmuted by its user while the others were silent.
    woken: Option<&'static str>,
    /// Left as the default before its user's last move of the master showed.
    owed: std::collections::BTreeSet<&'static str>,
    /// The checks left until what was turned up plays.
    raised: u8,
    steps: Vec<String>,
}

#[allow(dead_code)]
impl Rounds {
    fn waits(&mut self, span: Duration) {
        while (self.backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
            self.backend.apply_late_write();
            self.backend.follow_volumes();
        }
        passes(&mut self.backend, span);
    }

    fn new(seed: u64) -> Rounds {
        let mut random = Random(seed);
        let (untagged, late, stands_in) = (random.coin(), random.coin(), random.coin());
        let source = if random.coin() {
            SourceId::WholeSystem
        } else {
            SourceId::App { root_pid: 4242 }
        };
        let mut backend = backend(untagged);
        backend.add_app(4242, "player.exe");
        backend.connect_output(HEADSET, "Headset");
        backend.set_output_level(HEADSET, 0.9);
        let stand_in = stands_in.then(|| with_stand_in(&mut backend));
        let mut rounds = Rounds {
            backend,
            stand_in,
            steps: vec![format!(
                "{source:?}, untagged {untagged}, late {late}, stand-in {stands_in}"
            )],
            random,
            source,
            untagged,
            late,
            streams: true,
            default: SPEAKERS,
            unplugged: false,
            chosen: BTreeMap::from([
                (SPEAKERS, position_db(70.0)),
                (HEADSET, position_db(90.0)),
                (DESK, row_db(60.0, 0.0)),
            ]),
            muted: std::collections::BTreeSet::new(),
            desk: BTreeMap::new(),
            masters: [SPEAKERS].into(),
            newcomer: None,
            folds: None,
            woken: None,
            owed: std::collections::BTreeSet::new(),
            raised: 0,
        };
        rounds.readies();
        rounds.backend.start(&rounds.source).unwrap();
        lets_time_pass(&mut rounds.backend);
        rounds
    }

    fn readies(&mut self) {
        self.backend.set_output_enabled(HEADSET, true).unwrap();
        self.backend.set_output_volume(HEADSET, 100.0);
        self.backend.list_outputs().unwrap();
        if self.late {
            self.backend.delay_volume_writes();
        }
    }

    fn notes_the_desk(&mut self, id: &'static str) {
        if self.streams {
            self.desk.insert(id, gain_db(&self.backend, DESK));
        }
    }

    fn heard(&mut self) -> BTreeMap<&'static str, f64> {
        let ids = [SPEAKERS, HEADSET, DESK].into_iter();
        ids.filter(|id| *id != HEADSET || !self.unplugged)
            .map(|id| (id, audible(heard_db(&mut self.backend, id))))
            .collect()
    }

    /// What `id`'s own volume reads, or AudioSync keeps for it, is the level its user has it at.
    fn takes_the_level(&mut self, id: &'static str, position: f64) {
        self.chosen.insert(id, position_db(position * 100.0));
        self.folds = self.folds.filter(|folds| *folds != id);
    }

    /// Something was turned up: a late write is followed at the check after it shows.
    fn raises(&mut self) {
        self.raised = if self.late { 2 } else { 1 };
    }

    fn moves_the_default(&mut self, to: &'static str) {
        let left = self.default;
        self.default = to;
        if self.streams {
            let first = self.masters.insert(to);
            // The system plays there itself: past the row and Master the first time, as in every
            // version so far and a repair of its own, and past a mute that doesn't show yet.
            let itself = self.source == SourceId::WholeSystem
                && (first || self.backend.oldest_late_write().is_some());
            // Only the others stay silent after a silent master (S506), and one its user raised or
            // unmuted by hand meanwhile plays as it was left.
            let own = first || self.woken == Some(to);
            // The quieter level counted while its user's last move hadn't shown (S523).
            if itself || self.owed.remove(to) || (own && self.others_are_silent()) {
                self.newcomer = Some(to);
            }
            if self.backend.oldest_late_write().is_some() {
                self.owed.insert(left);
            }
        }
        self.backend.set_default_output(to);
        if let Some((fake, _)) = &self.stand_in {
            let mut fake = fake.0.borrow_mut();
            fake.console = Some(to.to_owned());
            fake.multimedia = Some(to.to_owned());
        }
        self.desk.remove(left);
        self.notes_the_desk(left);
        follow_default(&mut self.backend);
        self.folds = Some(to);
    }

    /// A stop leaves the default output as it plays, muted too (S526).
    fn keeps_the_mute(&mut self) {
        let shown = self.backend.oldest_late_write().is_none();
        if shown && volume(&mut self.backend, self.default).1 {
            self.muted.insert(self.default);
        }
    }

    fn others_are_silent(&self) -> bool {
        gain_of(&self.backend, DESK) == Some(0.0)
    }

    /// The other of the two, which the default output's volume isn't.
    fn follower(&self) -> Option<&'static str> {
        match self.default {
            SPEAKERS => (!self.unplugged).then_some(HEADSET),
            _ => Some(SPEAKERS),
        }
    }

    fn step(&mut self) {
        // No third move of a user's comes before the first one's write shows.
        let before = self.heard();
        self.waits(MOVE);
        while (self.backend.oldest_late_write()).is_some_and(|age| age >= MOVE * 2) {
            self.backend.apply_late_write();
            self.backend.follow_volumes();
        }
        self.check(self.streams.then_some(before));
        let mut before = self.heard();
        let was = self.streams;
        match self.random.below(16) {
            0..=3 => {
                let to = self.random.position();
                self.steps.push(format!("the master to {to}"));
                // While its fold doesn't show, any move may be one up from there.
                if f64::from(to) * 100.0 > self.backend.master_volume()
                    || self.others_are_silent()
                    || self.folds == Some(self.default)
                {
                    self.raises();
                }
                self.backend.set_master_volume(f64::from(to) * 100.0);
                if !self.streams {
                    self.woken = Some(self.default);
                }
                self.takes_the_level(self.default, f64::from(to));
                self.muted.remove(self.default);
            }
            4 => {
                let muted = self.random.coin();
                self.steps.push(format!("the master's mute {muted}"));
                if !muted {
                    self.raises();
                }
                self.backend.mute_master(muted);
                if muted {
                    self.muted.insert(self.default);
                } else {
                    // At 0 it brings back a level it had (S493).
                    let position = self.backend.master_volume() / 100.0;
                    self.takes_the_level(self.default, position);
                    self.muted.remove(self.default);
                }
            }
            5 | 6 => {
                let Some(id) = self.follower() else { return };
                lets_time_pass(&mut self.backend);
                let now = level(&mut self.backend, id) as f32;
                let mut to = self.random.position();
                if (to - now).abs() < 0.05 {
                    to = (to + 0.1) % 1.0;
                }
                self.steps.push(format!("{id}'s own slider to {to}"));
                self.raises();
                self.woken = Some(id);
                self.backend.set_output_level(id, to);
                self.backend.follow_volumes();
                self.takes_the_level(id, f64::from(to));
                if self.desk.contains_key(id) {
                    self.notes_the_desk(id);
                }
            }
            7 => {
                let Some(id) = self.follower() else { return };
                lets_time_pass(&mut self.backend);
                // While Master is silent AudioSync may have muted it itself.
                if volume(&mut self.backend, id).1 != self.muted.contains(id) {
                    return;
                }
                let muted = self.random.coin();
                self.steps.push(format!("{id}'s own mute {muted}"));
                if !muted {
                    self.raises();
                }
                self.woken = (!muted).then_some(id);
                self.backend.mute_output(id, muted);
                if muted {
                    self.muted.insert(id);
                } else {
                    self.muted.remove(id);
                }
            }
            8 | 9 => {
                let Some(id) = self.follower() else { return };
                self.steps.push(format!("{id} is picked"));
                if !self.late {
                    lets_time_pass(&mut self.backend);
                }
                self.moves_the_default(id);
            }
            10 | 11 => {
                if !self.late {
                    lets_time_pass(&mut self.backend);
                }
                self.unplugged = !self.unplugged;
                if self.unplugged {
                    self.steps.push("the headphones out".to_owned());
                    self.folds = self.folds.filter(|id| *id != HEADSET);
                    self.backend.disconnect_output(HEADSET);
                    if self.default == HEADSET {
                        self.moves_the_default(SPEAKERS);
                    }
                } else {
                    self.steps.push("the headphones in".to_owned());
                    self.backend.connect_output(HEADSET, "Headset");
                    before.insert(HEADSET, f64::INFINITY);
                    self.moves_the_default(HEADSET);
                }
            }
            12 => {
                self.steps.push(format!("streams {}", !self.streams));
                if self.streams {
                    self.backend.stop();
                    self.keeps_the_mute();
                } else {
                    self.raises();
                    self.masters.insert(self.default);
                    self.backend.start(&self.source).unwrap();
                    let remembered = self.follower().filter(|id| !self.masters.contains(id));
                    self.folds = remembered.or(self.folds);
                }
                self.streams = !self.streams;
            }
            13 => self.is_killed(),
            _ => {
                let span = Duration::from_millis(self.random.below(800));
                self.steps.push(format!("{span:?} pass"));
                while (self.backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE)
                {
                    self.backend.apply_late_write();
                    self.backend.follow_volumes();
                }
                passes(&mut self.backend, span);
            }
        }
        self.backend.follow_volumes();
        self.check(was.then_some(before));
    }

    fn check(&mut self, mut before: Option<BTreeMap<&'static str, f64>>) {
        if TRACES.get() {
            let ids: &[&str] = if self.unplugged {
                &[SPEAKERS, DESK]
            } else {
                &[SPEAKERS, HEADSET, DESK]
            };
            let more = state_of(&mut self.backend, ids);
            let user = format!(" [default {}, chosen {:?}]", self.default, self.chosen);
            self.steps.last_mut().unwrap().push_str(&(more + &user));
        }
        if let (Some(newcomer), Some(before)) = (self.newcomer.take(), &mut before) {
            before.remove(newcomer);
        }
        let heard = self.heard();
        let shown = self.backend.oldest_late_write().is_none();
        if shown && let Some(id) = self.folds.take() {
            let (level, _) = volume(&mut self.backend, id);
            self.takes_the_level(id, f64::from(level));
        }
        // What a fold took reads up to a step of the device off once it shows.
        let step = if self.late { 0.75 } else { STEP_DB };
        if self.streams {
            for (id, now) in &heard {
                let was = before.as_ref().and_then(|before| before.get(id));
                if let Some(was) = was.filter(|_| self.raised == 0) {
                    assert!(now <= &(was + step), "{id} went from {was} to {now} dB");
                }
                if shown {
                    let most = audible(self.chosen[id]);
                    assert!(now <= &(most + STEP_DB), "{id} at {now} dB, set to {most}");
                    let silent = self.muted.contains(id);
                    assert!(!silent || now.is_infinite(), "{id} muted, at {now} dB");
                }
            }
        }
        if shown {
            self.raised = self.raised.saturating_sub(1);
        }
    }

    /// Down with the desk from the level its user had it at, and no further.
    fn check_the_follower(&mut self) {
        lets_time_pass(&mut self.backend);
        self.check(None);
        let Some(id) = self.follower() else { return };
        let (now, chosen) = (heard_db(&mut self.backend, id), self.chosen[id]);
        // It took what a volume at its lowest couldn't (S527).
        let row = row_db(self.backend.policy.settings(id).volume, 0.0);
        let Some(desk) = self.desk.get(id).filter(|desk| desk.is_finite()) else {
            return;
        };
        let by = (gain_db(&self.backend, DESK) - desk).min(0.0);
        if !self.muted.contains(id) && chosen.is_finite() && by.is_finite() {
            let (now, law) = (audible(now), audible(chosen + by + row));
            assert!((now - law).abs() < STEP_DB, "{id} at {now} dB, not {law}");
        }
    }

    fn is_killed(&mut self) {
        if self.unplugged {
            return;
        }
        self.steps.push("AudioSync is killed".to_owned());
        lets_time_pass(&mut self.backend);
        self.keeps_the_mute();
        self.backend = relaunched(&mut self.backend, self.default, None);
        self.backend.add_app(4242, "player.exe");
        self.backend.read_decibels(self.untagged);
        if let Some((fake, store)) = &self.stand_in {
            let switch = (Box::new(fake.clone()), Box::new(store.clone()));
            self.backend.set_default_switch(switch.0, switch.1);
        }
        self.readies();
        self.streams = false;
    }

    /// Stopped, an output that was the default is at its user's own level.
    fn ends(&mut self) {
        self.steps.push("the end".to_owned());
        if self.streams {
            self.backend.stop();
        }
        lets_time_pass(&mut self.backend);
    }
}

/// The least time between two moves of a user's.
const MOVE: Duration = Duration::from_millis(100);

/// Moves of the slider, mutes, passes of time, starts and stops around an
/// output's first start, each write showing up to half a second late.
fn a_first_start(seed: u64, backend: &mut MockBackend, steps: &mut Vec<String>) {
    let mut random = Random(seed.wrapping_mul(31) ^ 0x5EED);
    backend.read_decibels(random.coin());
    let row = 5 + random.below(96);
    backend.set_output_volume(SPEAKERS, row as f64);
    let _stand_in = random.coin().then(|| with_stand_in(backend));
    backend.delay_volume_writes();
    steps.push(format!("row {row}"));
    let mut set = None;
    let mut streams = false;
    let mut raised = false;
    for _ in 0..12 {
        let was = backend.master_volume();
        let desk = streams.then(|| gain_db(backend, DESK));
        let mut up = 0.0;
        match random.below(11) {
            0..=3 => {
                let to = f64::from(random.position()) * 100.0;
                steps.push(format!("the master to {to:.0}"));
                up = (position_db(to) - position_db(was)).max(0.0);
                // Up from 0 or a mute brings the others back at the level they had.
                if to > 0.0 && (was <= 0.0 || raised) {
                    up = f64::INFINITY;
                }
                backend.set_master_volume(to);
                set = Some(to);
            }
            4 => {
                let muted = random.coin();
                steps.push(format!("the master's mute {muted}"));
                backend.mute_master(muted);
                if !muted {
                    up = f64::INFINITY;
                    set = set.filter(|to| *to > 0.0);
                }
            }
            5..=8 => {
                let span = Duration::from_millis(random.below(700));
                steps.push(format!("{span:?} pass"));
                while (backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
                    backend.apply_late_write();
                    backend.follow_volumes();
                }
                passes(backend, span);
            }
            _ => {
                steps.push(format!("streams {}", !streams));
                if streams {
                    backend.stop();
                } else {
                    backend.start(&SourceId::WholeSystem).unwrap();
                }
                streams = !streams;
            }
        }
        backend.follow_volumes();
        if TRACES.get() {
            let more = state_of(backend, &[SPEAKERS, DESK]);
            steps.last_mut().unwrap().push_str(&more);
        }
        if up > 0.0 {
            raised = true;
        }
        if streams && let Some(desk) = desk {
            let now = gain_db(backend, DESK);
            assert!(
                raised || audible(now) <= audible(desk) + 0.3,
                "the desk from {desk} to {now} dB"
            );
        }
        if backend.oldest_late_write().is_none() {
            raised = false;
            is_no_louder(backend, set);
        }
    }
    lets_time_pass(backend);
    is_no_louder(backend, set);
}

fn is_no_louder(backend: &mut MockBackend, set: Option<f64>) {
    let Some(to) = set else { return };
    let (now, shown) = (level(backend, SPEAKERS) * 100.0, backend.master_volume());
    assert!(now <= to + 0.6, "the speakers at {now}, set to {to}");
    assert!(shown <= to + 0.6, "the slider at {shown}, set to {to}");
}

fn why(panic: Box<dyn std::any::Any + Send>) -> String {
    let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
    (panic.downcast_ref::<String>().cloned().or(text)).unwrap_or_default()
}

fn print_of(backend: &MockBackend, more: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{:?} {more}", backend.volume_record().writes()).hash(&mut hasher);
    hasher.finish()
}

struct Played {
    steps: Vec<String>,
    why: Option<String>,
    wrote: u64,
}

/// `code`: 0 with the repair, 1 without it, 2 its first half alone.
fn play(walk: &str, seed: u64, code: u8, old_account: bool, traces: bool) -> Played {
    super::system_master::PLAYS.set(code);
    OLD_ACCOUNT.set(old_account);
    TRACES.set(traces);
    let mut steps = Vec::new();
    let (run, wrote) = match walk {
        "law" => {
            let mut law = Walk::new(seed);
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for _ in 0..40 {
                    law.step();
                }
                law.ends();
            }));
            let wrote = print_of(&law.backend, "");
            steps.append(&mut law.steps);
            (run, wrote)
        }
        "rounds" => {
            let mut rounds = Rounds::new(seed);
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for _ in 0..30 {
                    rounds.step();
                }
                rounds.ends();
            }));
            let wrote = print_of(&rounds.backend, "");
            steps.append(&mut rounds.steps);
            (run, wrote)
        }
        _ => {
            let mut backend = updated(5.0 + Random(seed).below(96) as f64);
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                a_first_start(seed, &mut backend, &mut steps);
            }));
            (run, print_of(&backend, ""))
        }
    };
    super::system_master::PLAYS.set(0);
    OLD_ACCOUNT.set(false);
    TRACES.set(false);
    Played {
        steps,
        why: run.err().map(why),
        wrote,
    }
}

const WAYS: [(&str, u8, bool); 6] = [
    ("with", 0, false),
    ("without", 1, false),
    ("first half", 2, false),
    ("with, old account", 0, true),
    ("without, old account", 1, true),
    ("first half, old account", 2, true),
];

/// Every step of one order with the repair and without it, and how it ends in the other ways.
fn trace(walk: &str, seed: u64) -> String {
    let mut out = format!("#### {walk} {seed}\n");
    for (name, code, old) in WAYS {
        if old && walk != "law" {
            continue;
        }
        let played = play(walk, seed, code, old, code < 2 && !old);
        let why = played.why.as_deref().unwrap_or("green");
        let steps = played.steps.len();
        out += &format!(
            "{walk} {seed} {name}: {why} [{steps} steps, {:x}]\n",
            played.wrote
        );
        if code < 2 && !old {
            for step in &played.steps {
                out += &format!(
                    "    {}\n",
                    step.replace("{0.0.0.00000000}.", "")
                        .replace(['\n', '\t'], " ")
                );
            }
        }
    }
    out
}

fn kind(why: &str) -> String {
    let mut out = String::new();
    for part in why
        .replace("{0.0.0.00000000}.", "")
        .split_inclusive(|c: char| !c.is_ascii_digit() && c != '.')
    {
        let digits = part.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
        if digits.len() < part.len() {
            out.push('#');
        }
        out += digits;
    }
    out
}

/// The order to where it goes red, and how long that lasts.
fn aftermath(seed: u64, code: u8, old_account: bool) -> String {
    super::system_master::PLAYS.set(code);
    OLD_ACCOUNT.set(old_account);
    TRACES.set(true);
    let mut law = Walk::new(seed);
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..40 {
            law.step();
        }
        law.ends();
    }));
    TRACES.set(false);
    let mut out = law.steps.iter().fold(String::new(), |out, step| {
        out + "    "
            + step
            + "
"
    });
    out += &format!(
        "    RED: {:?}
",
        run.err().map(why)
    );
    let ids = [law.default, DESK];
    let backend = &mut law.backend;
    let go = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..12 {
            let span = Duration::from_millis(100);
            while (backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
                backend.apply_late_write();
                backend.follow_volumes();
            }
            passes(backend, span);
            out += &format!(
                "    0.1 s later{}
",
                state_of(backend, &ids)
            );
        }
        for _ in 0..12 {
            passes(backend, Duration::from_millis(500));
        }
        out += &format!(
            "    6 s later{}
",
            state_of(backend, &ids)
        );
        let to = (backend.master_volume() - 1.0).max(1.0);
        backend.set_master_volume(to);
        all_show(backend);
        out += &format!(
            "    his next touch, to {to}{}
",
            state_of(backend, &ids)
        );
    }));
    if go.is_err() {
        out += "    panicked after it
";
    }
    super::system_master::PLAYS.set(0);
    OLD_ACCOUNT.set(false);
    out.replace("{0.0.0.00000000}.", "")
}

#[test]
fn an_unmute_after_the_output_went_is_not_all_that_is_heard_of_a_first_start() {
    std::panic::set_hook(Box::new(|_| {}));
    for seed in [6_200_018_456, 6_200_000_256] {
        for (name, code, old) in WAYS {
            println!(
                "#### {seed} {name}
{}",
                aftermath(seed, code, old)
            );
        }
    }
    scenes();
}
/// He turns down, stops and starts again before the speaker shows the move.
fn turned_down_stopped_and_started(first: bool, twice: bool, stand_in: bool, away: u64) -> String {
    let mut out = String::new();
    let mut backend = updated(50.0);
    backend.set_output_level(SPEAKERS, 0.25);
    let _fakes = stand_in.then(|| with_stand_in(&mut backend));
    backend.list_outputs().unwrap();
    backend.delay_volume_writes();
    fn say(out: &mut String, backend: &mut MockBackend, what: &str) {
        let own = level(backend, SPEAKERS);
        let slider = backend.master_volume();
        let others = gain_of(backend, DESK).map(|gain| 20.0 * f64::from(gain).log10());
        *out += &format!("    {what}: speaker {own:.3}, slider {slider:.1}, others {others:.1?}\n");
    }
    fn wait(backend: &mut MockBackend, span: Duration) {
        while (backend.oldest_late_write()).is_some_and(|age| age + span >= LATE_WRITE) {
            backend.apply_late_write();
            backend.follow_volumes();
        }
        passes(backend, span);
    }
    backend.start(&SourceId::WholeSystem).unwrap();
    say(&mut out, &mut backend, "start");
    if !first {
        for _ in 0..12 {
            wait(&mut backend, Duration::from_millis(500));
        }
        backend.set_master_volume(60.0);
        for _ in 0..12 {
            wait(&mut backend, Duration::from_millis(500));
        }
        say(&mut out, &mut backend, "60 and six seconds later");
    }
    if twice {
        backend.set_master_volume(1.0);
        say(&mut out, &mut backend, "to 1");
    }
    backend.set_master_volume(5.0);
    say(&mut out, &mut backend, "to 5");
    backend.stop();
    say(&mut out, &mut backend, "stop");
    if away > 0 {
        wait(&mut backend, Duration::from_millis(away));
    }
    backend.start(&SourceId::WholeSystem).unwrap();
    say(&mut out, &mut backend, "start");
    for _ in 0..8 {
        wait(&mut backend, Duration::from_millis(100));
        say(&mut out, &mut backend, "0.1 s");
    }
    for _ in 0..12 {
        wait(&mut backend, Duration::from_millis(500));
    }
    say(&mut out, &mut backend, "six seconds later");
    backend.set_master_volume(4.0);
    wait(&mut backend, Duration::from_millis(700));
    say(&mut out, &mut backend, "to 4 and 0.7 s");
    out
}

fn scenes() {
    for first in [true, false] {
        for twice in [true, false] {
            for stand_in in [true, false] {
                for away in [0, 200] {
                    let run = std::panic::catch_unwind(|| {
                        turned_down_stopped_and_started(first, twice, stand_in, away)
                    });
                    println!(
                        "#### scene: before the first fold shows {first}, two moves {twice}, silent output {stand_in}, {away} ms between\n{}",
                        run.unwrap_or_else(|_| "    panicked\n".to_owned())
                    );
                }
            }
        }
    }
}
