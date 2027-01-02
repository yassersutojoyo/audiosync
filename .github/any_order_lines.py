"""Makes any_order_tests.rs print every step of its orders, over this version or over 0.9.4 (this branch only)."""
import re
import sys

source, target, old = sys.argv[1], sys.argv[2], sys.argv[3] == "0.9.4"
FAKES = "desktop/src/audio/default_output.rs"
DRIVER = "desktop/src/audio/mock.rs"
with open(source, encoding="utf-8", newline="") as file:
    text = file.read()


def change(was, now, times=1):
    global text
    if text.count(was) != times:
        raise SystemExit(f"{text.count(was)} places, not {times}, for {was!r}")
    text = text.replace(was, now)


head, found, _ = text.partition("// covers: S70, S71, S472, S521, S522, S524, S525\n#[test]\n")
if not found:
    raise SystemExit("no end of the model")
text = head
change("use std::collections::", "#![allow(warnings)]\n\nuse std::collections::")
# What one version drew by its own state, the other does too.
change("""            && self.aside.coin()
            && self.audio().set_device_volume(""", """            && self.aside.coin();
        // The key on the default draws nothing, so 0.9.4 may move another output there.
        let drawn = output < DEN || self.console().is_none();
        let slid = if drawn { chosen("slid", slid) } else { slid }
            && self.audio().set_device_volume(""")
change("        let linux = random.coin();\n", "        let drawn = random.coin();\n        let linux = ON_LINUX.get() || drawn && !ON_WINDOWS.get();\n")
change("        fake.endpoints.push(desk);\n", "        fake.endpoints.push(desk);\n        if NO_CABLE.get() {\n            fake.endpoints.retain(|one| one.id != CABLE);\n        }\n")
change("        audio.connect_output_as(CABLE, \"Cable\", OutputKind::Virtual);\n", """        if !NO_CABLE.get() {
            audio.connect_output_as(CABLE, "Cable", OutputKind::Virtual);
        }
        if ONE_APP.get() {
            audio.add_app(4321, "player.exe");
        }
""")
change("DebugLog::default()", "traced_log(&self.dir)")
change("        let set = self.fake.set_default(id, role);\n", """        let takes = std::env::var("AUDIOSYNC_SETTING_TAKES").ok();
        let takes = takes.and_then(|ms| ms.parse().ok()).unwrap_or(0);
        std::thread::sleep(Duration::from_millis(takes));
        let set = self.fake.set_default(id, role);
        default_moved(if set.is_ok() { "the app" } else { "no one, the app's write failed," }, id);
""")
change("            fake.by_itself = Some(system_takes(&fake, &sinks));\n", "            let taken = system_takes(&fake, &sinks);\n            default_moved(\"Linux, left to it by the app,\", &taken);\n            fake.by_itself = Some(taken);\n")
change("        self.stranded = next == CABLE && self.console().as_deref() == Some(id);\n", """        self.stranded = next == CABLE && self.console().as_deref() == Some(id);
        if self.console().as_deref() == Some(id) {
            default_moved("the system, as it was unplugged,", &next);
        }
""")
change("                fake.console = Some(taken.clone());\n", """                if fake.console.as_ref() != Some(&taken) {
                    default_moved("the system, as an output was plugged in,", &taken);
                }
                fake.console = Some(taken.clone());
""")
change("            sinks.had = Some(id.clone());\n", "            sinks.had = Some(id.clone());\n            default_moved(\"he\", &id);\n")
# A fade takes its output's own time here, by the order's clock, where the mock's takes none.
change("        let mut audio = MockBackend::empty();\n",
       "        let mut audio = MockBackend::empty();\n        audio.driver().hold_fades(!AT_ONCE.get());\n")
change("""        self.audio().driver().hold_fades(false);
        for polls in 1..=span / POLL {
            for entry in &mut self.audio().retiring {
                entry.since -= Duration::from_millis(POLL);
            }
""", """        STILL.set(false);
        self.audio().driver().hold_fades(!AT_ONCE.get());
        for _ in 0..span / POLL {
            let polls = LOOKS.get() + 1;
            LOOKS.set(polls);
            self.pass(NOTICE);
""")
change("""            self.act(|app| app.follow_outputs());
            self.act(|app| app.poll());
""", """            self.act(|app| app.follow_outputs());
            self.pass(POLL - NOTICE);
            self.act(|app| app.poll());
""")
# A wait told to the 100 ms: the system's notice 50 ms into each, and the app's look at every 500 ms of the clock.
change("""        STILL.set(false);
        self.audio().driver().hold_fades(!AT_ONCE.get());
""", """        STILL.set(false);
        self.audio().driver().hold_fades(!AT_ONCE.get());
        if FINE.get() {
            for _ in 0..span / BETWEEN_STEPS {
                self.pass(NOTICE);
                self.act(|app| app.follow_volumes());
                self.act(|app| app.follow_outputs());
                self.list_was_read();
                self.pass(BETWEEN_STEPS - NOTICE);
                if CLOCK.get() % POLL == 0 {
                    LOOKS.set(LOOKS.get() + 1);
                    self.audio().hold_ui_loop(Duration::from_millis(POLL));
                    if LOOKS.get() % 6 == 0 {
                        self.audio().default_checked = None;
                    }
                    self.act(|app| app.poll());
                    self.list_was_read();
                }
            }
            return;
        }
""")
change("        let idle = self.ended.elapsed();\n", "        self.know_copies();\n        let idle = self.ended.elapsed();\n")
change("Step::HoldFades => self.audio().driver().hold_fades(true),", "Step::HoldFades => {\n                STILL.set(true);\n                self.audio().driver().hold_fades(true);\n            }")
change("""            (fake.console.clone(), fake.multimedia.clone())
        };
        self.app = None;
""", """            (fake.console.clone(), fake.multimedia.clone())
        };
        self.audio().driver().hold_fades(false);
        self.app = None;
""")
# The writes of a quit or a kill are made before the next launch's first line, so they are printed there.
change("        self.free_file();\n", "        self.leaves(\"comes to\");\n        self.free_file();\n        self.leaves(\"read the file, then\");\n", 2)
change("        self.write_down();\n        self.app = None;\n", "        self.write_down();\n        self.leaves(\"shut down, then\");\n        TOLD.set(0);\n        self.app = None;\n")
change("        self.write_down();\n        let file = std::fs::read", "        self.write_down();\n        self.leaves(\"looked, then\");\n        TOLD.set(0);\n        let file = std::fs::read")
change("""    fn take(&mut self, step: Step) {
""", """    fn take(&mut self, step: Step) {
        if !matches!(step, Step::Wait(_) | Step::HoldFades) && !STILL.get() && !AT_ONCE.get() && !FINE.get() {
            self.pass(BETWEEN_STEPS);
        }
""")
change("        if self.aside.coin() {\n            return;", "        if chosen(\"stays\", self.aside.coin()) {\n            return;")
change("let Some(back) = back.filter(|back| !near(*back, dev.level, 0.001)) else {",
       "let Some(back) = chosen_level(\"back\", back.filter(|back| !near(*back, dev.level, 0.001))) else {")
change("if free && self.aside.coin() {", "if chosen(\"hidden\", free && self.aside.coin()) {")
text = text.replace("self.act(|app| app.poll());", "self.act(|app| app.poll());\n        LAST_LOOK.set(CLOCK.get());")
with open(DRIVER, encoding="utf-8", newline="") as file:
    driver = file.read()
lists = "    fn outputs(&mut self) -> Result<Listing, BackendError> {\n"
if driver.count(lists) != 1:
    raise SystemExit(f"{DRIVER}: no one list of the outputs")
driver = driver.replace(lists, lists + "        LISTS_READ.set(LISTS_READ.get() + 1);\n") + """
thread_local! {
    pub(crate) static LISTS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
"""
with open(DRIVER, "w", encoding="utf-8", newline="") as file:
    file.write(driver)
if not old:
    # The third column: this version, where every report of a volume makes the app look (fe3147ce3 undone).
    ADAPTER = "desktop/src/adapter.rs"
    with open(ADAPTER, encoding="utf-8", newline="") as file:
        adapter = file.read()
    gate = "        if !self.audio.master_is_system_volume() {\n"
    if adapter.count(gate) != 1:
        raise SystemExit(f"{ADAPTER}: no one gate")
    adapter = adapter.replace(gate, """        #[cfg(test)]
        let undone = GATE_UNDONE.get();
        #[cfg(not(test))]
        let undone = false;
        if !undone && !self.audio.master_is_system_volume() {
""")
    adapter += """
#[cfg(test)]
thread_local! {
    pub(crate) static GATE_UNDONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
"""
    with open(ADAPTER, "w", encoding="utf-8", newline="") as file:
        file.write(adapter)
if old:
    change("use audiosync_core::policy::master_mute::MasterUnmute;\n", "")
    change("gain_for_position, own_joining, zoned_output_gain", "gain_for_position, zoned_output_gain")
    text, cut = re.subn(r"    fn is_configured\(&mut self\).*?\n    }\n\n    fn clear_default\(&mut self\).*?\n    }\n\n", "", text, flags=re.S)
    if cut != 1:
        raise SystemExit("no clear_default")
    change("        audio.read_decibels(self.linux);\n", "")
    text = text.replace("self.act(|app| app.follow_volumes())", "self.act(|_| ())")
    text = text.replace("self.act(|app| app.follow_outputs())", "self.act(|_| ())")
    change("self.app.as_ref().unwrap().snapshot().master_unmute", "None::<f64>")
    change("app.snapshot().master_unmute", "None")
    change("self.app.as_mut().unwrap().keep_master_unmute(level);", "let _ = level;")
    change("CastSpeakers::stream_gain", "|_| 0.0_f64")
    change("audio.own_output_plays", "false")
    change("{CABLE, Calls, Fake, HEADSET, SPEAKERS, Shared}", "{CABLE, Calls, Fake, SPEAKERS, Shared}")
    change("write.id().to_owned()", "match write { VolumeWrite::Level { id, .. } | VolumeWrite::Unmute { id } => id.clone() }")
    change("std::mem::take(&mut *self.audio().gains_given.borrow_mut())", "Vec::<(String, f32)>::new()")
    change("state.start_levels", "NO_STARTS", 4)
    text += """
const HEADSET: &str = "{0.0.0.00000000}.headset";
const NO_STARTS: &[Option<f64>] = &[];

fn own_joining(own: f64, _to: f64) -> f64 {
    own
}

/// 0.9.4 forgets it at a quit and starts at 50 (its view.rs, `unmute_to`).
#[derive(Clone, Copy)]
struct MasterUnmute(f64);

impl Default for MasterUnmute {
    fn default() -> Self {
        MasterUnmute(50.0)
    }
}

impl MasterUnmute {
    fn restored(_: Option<f64>) -> Self {
        Self::default()
    }
    fn moved(&mut self, level: f64) {
        if level >= 5.0 {
            self.0 = level;
        }
    }
    fn muting(&mut self, _: f64) {}
    fn at_most(&mut self, _: f64) {}
    fn unmute_to(&self) -> f64 {
        self.0
    }
}
"""
    with open(FAKES, encoding="utf-8", newline="") as file:
        fakes = file.read()
    for was, now in [
        ("        pub(crate) multimedia: Option<String>,\n", "        pub(crate) by_itself: Option<String>,\n"),
        ("                multimedia: Some(SPEAKERS.to_owned()),\n", "                by_itself: None,\n"),
    ]:
        if fakes.count(was) != 1:
            raise SystemExit(f"no one place for {was!r}")
        fakes = fakes.replace(was, was + now)
    with open(FAKES, "w", encoding="utf-8", newline="") as file:
        file.write(fakes)
else:
    change("        let cleared = self.fake.clear_default();\n", """        let cleared = self.fake.clear_default();
        note(format!("CLEARED {}", env!("CARGO_PKG_VERSION")));
""")
text += """
const OLD: bool = %s;

thread_local! {
    static LINES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static CHOICES: std::cell::RefCell<std::collections::VecDeque<String>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static MADE: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static STEP: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The app's own log of the orders in AUDIOSYNC_TRACED, and how much of it is printed.
    static TRACED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOGS: std::cell::RefCell<Vec<(DebugLog, PathBuf, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Between two of his steps, and until the system tells of a new default.
const BETWEEN_STEPS: u64 = 100;
const NOTICE: u64 = 50;

thread_local! {
    /// How long each output's fade takes, the moved desk's as the desk's.
    static OWN_FADES: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([20; 3]) };
    /// His steps come at once, so no fade ends between them.
    static STILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The any-order test's own timing: no time between his steps, and a fade ends at once unless held.
    static AT_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOOKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The order's clock, and its reading at the app's last look, in ms.
    static CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static LAST_LOOK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The order's waits are told to the 100 ms, and no time passes between his other steps.
    static FINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How often the app had read the list of the outputs, and the clock's reading at the last time.
    static LIST: std::cell::Cell<(usize, u64)> = const { std::cell::Cell::new((0, 0)) };
    /// Whether an order drawn on Windows is played as its Linux twin.
    static ON_LINUX: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether an order drawn on Linux is played as its Windows twin.
    static ON_WINDOWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the computer has no silent output, and whether one app is picked as the source.
    static NO_CABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ONE_APP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// How many of this launch's volume writes are printed.
    static TOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The order takes the choices already made for it.
    static REPLAYS: std::cell::Cell<bool> = const { std::cell::Cell::new(OLD) };
    /// Each copy's output, and for how long it has faded.
    static COPIES: std::cell::RefCell<Vec<(Arc<SharedGain>, String, u64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl World {
    /// The levels written since the last line, and the ones owed, at a quit or a kill.
    fn leaves(&mut self, when: &str) {
        let at = self.at;
        let audio = self.audio();
        let writes = audio.volume_record().writes();
        let wrote: Vec<(String, f32)> = writes[TOLD.get().min(writes.len())..].iter().filter_map(|write| match write {
            crate::audio::mock::VolumeWrite::Level { id, level } => Some((id.clone(), *level)),
            _ => None,
        }).collect();
        TOLD.set(writes.len());
        let stored = &audio.local_volumes.stored;
        note(format!(
            "LEAVES {} step {at} {when} wrote {wrote:?} found {:?} remembered {:?} left {:?}",
            env!("CARGO_PKG_VERSION"), stored.found, stored.remembered, stored.left
        ));
    }

    fn list_was_read(&self) {
        let read = crate::audio::mock::LISTS_READ.get();
        if read != LIST.get().0 {
            LIST.set((read, CLOCK.get()));
        }
    }

    fn know_copies(&mut self) {
        let Some(session) = &self.audio().session else {
            return;
        };
        COPIES.with_borrow_mut(|copies| {
            for (id, playing) in &session.outputs {
                if !copies.iter().any(|(gain, ..)| Arc::ptr_eq(gain, &playing.gain)) {
                    copies.push((Arc::clone(&playing.gain), id.clone(), 0));
                }
            }
        });
    }

    /// `ms` pass: a copy whose output's fade takes no longer has ended.
    fn pass(&mut self, ms: u64) {
        CLOCK.set(CLOCK.get() + ms);
        self.know_copies();
        let fades = OWN_FADES.get();
        COPIES.with_borrow_mut(|copies| {
            for entry in &mut self.audio().retiring {
                let (mut faded, mut age) = (true, None);
                for playing in &entry.outputs {
                    let known = copies.iter().position(|(gain, ..)| Arc::ptr_eq(gain, &playing.gain));
                    let at = known.unwrap_or_else(|| {
                        note(format!("FADES {} an output never seen to play", env!("CARGO_PKG_VERSION")));
                        copies.push((Arc::clone(&playing.gain), DESK.to_owned(), 0));
                        copies.len() - 1
                    });
                    let (_, id, since) = &mut copies[at];
                    *since += ms;
                    let output = REAL.iter().position(|one| *one == id.as_str()).unwrap_or(2).min(2);
                    faded &= *since >= fades[output];
                    age = Some(Duration::from_millis(*since));
                }
                // A network feed's alone has no output to fade.
                let age = age.unwrap_or_else(|| entry.since.elapsed() + Duration::from_millis(ms));
                let over = if faded { Duration::from_secs(1) } else { Duration::ZERO };
                entry.since = Instant::now() - age - over;
            }
        });
    }
}

fn traced_log(dir: &std::path::Path) -> DebugLog {
    if !TRACED.get() {
        return DebugLog::default();
    }
    LOGS.with_borrow_mut(|logs| {
        let path = dir.join(format!("launch-{}.log", logs.len()));
        let log = DebugLog::new(Some(path.clone()));
        logs.push((log.clone(), path, 0));
        log
    })
}

/// What the app logged at this step, and which network speakers its file has on.
fn tell_log(world: &World, seed: u64, at: usize) {
    let version = env!("CARGO_PKG_VERSION");
    LOGS.with_borrow_mut(|logs| {
        for (log, path, read) in logs.iter_mut() {
            log.flush(Duration::from_secs(5));
            let text = std::fs::read_to_string(path).unwrap_or_default();
            for line in text.lines().skip(*read) {
                note(format!("LOGGED {version} {seed} {at} {line}"));
            }
            *read = text.lines().count();
        }
    });
    let held = world.dir.join("held");
    let path = if world.held { &held } else { &world.path };
    if path.is_file() {
        let airplay = SettingsFile::at(path.clone()).load().0.airplay;
        let on: Vec<_> = airplay.iter().filter(|(_, saved)| saved.enabled).map(|(id, _)| id).collect();
        note(format!("DISK {version} {seed} {at} network speakers on in the file {on:?}, unread {}", world.held));
    }
}

fn note(line: String) {
    LINES.with_borrow_mut(|lines| lines.push(line));
}

/// Who moves the default output, and to where.
fn default_moved(who: &str, to: &str) {
    note(format!("MOVED {} step {} {who} to {to}", env!("CARGO_PKG_VERSION"), STEP.get()));
}

fn chosen(name: &str, own: bool) -> bool {
    chosen_level(name, own.then_some(1.0)).is_some()
}

fn chosen_level(name: &str, own: Option<f64>) -> Option<f64> {
    let own = kept_choice(name, own);
    MADE.with_borrow_mut(|made| made.push(format!("{name} {own:?}")));
    own
}

fn kept_choice(name: &str, own: Option<f64>) -> Option<f64> {
    CHOICES.with_borrow_mut(|choices| {
        let at = STEP.get();
        if REPLAYS.get() {
            // A step can end before its choice in one version only: its choice counts for no later step.
            let step = |choice: &String| choice.split_once(' ').map(|(step, _)| step.parse::<usize>().unwrap()).unwrap();
            while choices.front().is_some_and(|choice| step(choice) < at) {
                choices.pop_front();
            }
            let choice = choices.pop_front_if(|choice| choice.starts_with(&format!("{at} {name} ")))?;
            return choice.rsplit_once(' ')?.1.parse().ok();
        }
        choices.push_back(own.map_or(format!("{at} {name} none"), |own| format!("{at} {name} {own:?}")));
        own
    })
}

fn act_of(world: &World, step: Step) -> String {
    let id = |speaker: usize| match world.key(speaker) {
        SpeakerKey::Local(id) | SpeakerKey::AirPlay(id) | SpeakerKey::Cast(id) => id,
    };
    match step {
        Step::Quit { held } => format!("Quit({held})"),
        Step::Kill { held } => format!("Kill({held})"),
        Step::Switch(speaker, true) => format!("On({:?})", id(speaker)),
        Step::Switch(speaker, false) => format!("Off({:?})", id(speaker)),
        Step::NewZone(speaker) => format!("NewZone({:?})", id(speaker)),
        Step::JoinZone(speaker) => format!("JoinZone({:?})", id(speaker)),
        Step::Plug(output, true) if output == 2 => "Port(desk)".to_owned(),
        Step::Plug(output, _) => format!("Plug({:?})", id(output)),
        step => format!("{step:?}"),
    }
}

/// `seed` names the order in its lines, `drawn` makes its world.
fn walk_in_lines(seed: u64, drawn: u64, mut steps: Vec<Step>) {
    AT_ONCE.set(seed / 10_000 == 4 && seed != drawn);
    FINE.set(ON_AND_OFF_AGAIN.contains(&seed) || ON_AND_OFF_AGAIN.contains(&seed.wrapping_sub(100)));
    ON_LINUX.set((50_100..50_200).contains(&seed));
    ON_WINDOWS.set([50_050, 50_081].contains(&seed));
    NO_CABLE.set([50_072, 50_073, 50_172].contains(&seed));
    ONE_APP.set([50_071, 50_073, 50_171].contains(&seed));
    let walk = WALKS.fetch_add(1, Ordering::Relaxed);
    let dir = test_dir(&format!("order-lines-{walk}"));
    let traced = std::env::var("AUDIOSYNC_TRACED").unwrap_or_default();
    TRACED.set(traced.split(' ').any(|one| one == seed.to_string()));
    LOGS.take();
    COPIES.take();
    STEP.set(0);
    STILL.set(false);
    LOOKS.set(0);
    CLOCK.set(0);
    LAST_LOOK.set(0);
    LIST.set((0, 0));
    let mut draw = Random(drawn ^ 0x5DEE_CE66_D1CE_4E5B);
    OWN_FADES.set(if AT_ONCE.get() { [0; 3] } else { [(); 3].map(|()| [20, 200, 500][draw.index(3)]) });
    if [50_080, 50_180].contains(&seed) {
        OWN_FADES.set([500; 3]);
    }
    let [speakers, headset, desk] = OWN_FADES.get();
    note(format!(
        "FADES {} {seed} speakers {speakers} ms, headset {headset} ms, desk {desk} ms",
        env!("CARGO_PKG_VERSION")
    ));
    let mut world = World::new(&mut Random(drawn), dir.clone());
    steps.push(Step::Wait(8000));
    if ONE_APP.get() {
        let sources = world.app.as_ref().unwrap().snapshot().sources;
        let app = sources.iter().find(|one| one.kind == crate::ui_model::SourceKind::App).expect("an app to pick");
        world.act(|adapter| adapter.select_source(&app.id));
    }
    let picked = world.app.as_ref().unwrap().snapshot().source_id;
    note(format!("SOURCE {} {seed} {picked}, a silent output {}", env!("CARGO_PKG_VERSION"), !NO_CABLE.get()));
    TOLD.set(0);
    for (at, step) in steps.into_iter().enumerate() {
        world.at = at + 1;
        STEP.set(at + 1);
        let act = act_of(&world, step);
        let (zone, presets) = (world.zone_id().is_some(), world.book.presets.len());
        MADE.take();
        world.take(step);
        world.list_was_read();
        if FINE.get() {
            note(format!(
                "LIST {} {seed} {} {at} read {} ms ago, looked {} ms ago",
                env!("CARGO_PKG_VERSION"), world.linux, CLOCK.get() - LIST.get().1, CLOCK.get() - LAST_LOOK.get()
            ));
        }
        note(format!(
            "CHOSE {} {seed} {} {at} {:?} zone {zone} presets {presets}",
            env!("CARGO_PKG_VERSION"), world.linux, MADE.take()
        ));
        let levels = REAL.map(|id| {
            let there = world.present.contains(id);
            let read = world.audio().driver_mut().endpoint_volume(id).ok();
            read.filter(|_| there).map_or(-1.0, |volume| volume.level)
        });
        let console = world.console().unwrap_or_else(|| "none".to_owned());
        tell_log(&world, seed, at);
        let state = world.app.as_ref().unwrap().snapshot();
        let row = |id: &str| {
            let key = SpeakerKey::Local(id.to_owned()).to_string();
            let row = state.speaker(&key).map_or(-1.0, |speaker| speaker.volume);
            let zone = state.zones.iter().find(|zone| zone.members.contains(&key));
            (id.rsplit('.').next().unwrap_or(id).to_owned(), row, zone.map_or(100.0, |zone| zone.volume))
        };
        let rows = REAL.map(|id| row(id));
        let held = world.held;
        let linux = world.linux;
        let audio = world.audio();
        let playing = audio.playing_ids();
        let gain = |id: &String| audio.playing_params(id).map_or(-1.0, |params| params.gain);
        let airplay = audio.airplay_speakers().into_iter().filter(|one| one.enabled && one.playing).map(|one| one.id.to_string());
        let cast = audio.cast_speakers().into_iter().filter(|one| one.enabled && format!("{:?}", one.status) == "Playing");
        let network: Vec<String> = airplay.chain(cast.map(|one| one.id.to_string())).collect();
        let switch = &audio.default_switch;
        note(format!(
            "REAL {} {seed} {linux} {at} master {} unread {held} rows {rows:?} engaged {} switched {} holds {} fades {} network {network:?}",
            env!("CARGO_PKG_VERSION"), audio.master_volume(),
            switch.engaged(), switch.switched(), switch.holds_out_default(), audio.retiring.len()
        ));
        let gains: Vec<(String, f32)> = playing.iter().map(|id| (id.clone(), gain(id))).collect();
        let running = audio.running_source().is_some();
        let mut on: Vec<String> = audio.policy.enabled_ids().into_iter().map(str::to_owned).collect();
        on.extend(audio.enabled_airplay());
        on.extend(audio.cast_enabled().map(|id| id.to_string()));
        note(format!(
            "SAME {} {seed} {linux} {at} {act}: {levels:?} {console} {playing:?} on {on:?} gains {gains:?} running {running}",
            env!("CARGO_PKG_VERSION")
        ));
        let writes = audio.volume_record().writes();
        let wrote: Vec<(String, f32)> = writes[TOLD.get().min(writes.len())..].iter().filter_map(|write| match write {
            crate::audio::mock::VolumeWrite::Level { id, level } => Some((id.clone(), *level)),
            _ => None,
        }).collect();
        TOLD.set(writes.len());
        note(format!(
            "CLOCK {} {seed} {linux} {at} {} looked {}",
            env!("CARGO_PKG_VERSION"), CLOCK.get(), LAST_LOOK.get()
        ));
        let stored = &audio.local_volumes.stored;
        note(format!(
            "MEMO {} {seed} {linux} {at} wrote {wrote:?} found {:?} remembered {:?} left {:?}",
            env!("CARGO_PKG_VERSION"), stored.found, stored.remembered, stored.left
        ));
        if !OLD && let Some(fault) = world.out.fault.take() {
            note(format!("  MODEL {seed}, step {}: {}, {} {:+.1} dB", at + 1, fault.why, fault.who, fault.db));
        }
        for name in std::mem::take(&mut world.out.named).into_keys() {
            if !OLD {
                note(format!("  CAUSE {seed}, step {}: {name}", at + 1));
            }
        }
    }
    world.audio().driver().hold_fades(false);
    drop(world);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn drawn_orders_line_by_line() {
    let (from, count) = (asked("AUDIOSYNC_ORDERS_FROM", 0), asked("AUDIOSYNC_ORDERS", 4));
    let list = std::env::var("AUDIOSYNC_SEEDS").unwrap_or_default();
    let mut seeds: Vec<u64> = list.split(' ').flat_map(str::parse::<u64>).collect();
    if seeds.is_empty() {
        seeds.extend(from..from + count);
    }
    play_in_lines(seeds.into_iter().map(|seed| (seed, seed, steps_of(seed))).collect());
}

/// The red ones of orders 0 to 199, cut to the steps that matter.
fn late_levels() -> Vec<(u64, Vec<Step>)> {
    let quit = || Step::Quit { held: false };
    let (on, off) = (|output| Step::Switch(output, true), Step::Switch(0, false));
    vec![
        (59, vec![Step::Unplug(2), Step::Start, on(3), Step::DeviceLevel(0, 0.99, false), Step::Stop, on(4), Step::Plug(2, true)]),
        (66, vec![on(0), Step::DeviceLevel(0, 0.23, true), quit(), on(4)]),
        (113, vec![on(2), Step::Wait(500), Step::DeviceLevel(0, 0.36, true), Step::Stop, Step::Start, Step::SavePreset, Step::Recall(0)]),
        (149, vec![on(1), Step::DeviceLevel(1, 0.05, false), quit(), Step::Start]),
        (157, vec![on(2), Step::DeviceLevel(2, 0.39, false), Step::Stop, on(1)]),
        (161, vec![Step::Start, on(3), Step::DeviceLevel(0, 0.53, true), off, on(0)]),
        (193, vec![on(0), Step::DeviceLevel(0, 0.1, true), Step::Stop, on(3)]),
    ]
}

/// 600 ms, more than a look, after each level he sets before a Stop, a quit or an Off.
fn past_the_look(steps: Vec<Step>) -> Vec<Step> {
    let mut waited = Vec::new();
    for (at, step) in steps.iter().enumerate() {
        waited.push(*step);
        let next = steps[at + 1..].iter().find(|step| {
            matches!(step, Step::Wait(_) | Step::Stop | Step::Quit { .. } | Step::Switch(_, false))
        });
        if matches!(step, Step::DeviceLevel(..)) && !matches!(next, None | Some(Step::Wait(_))) {
            waited.push(Step::Wait(600));
        }
    }
    waited
}

/// From 10000 the short orders, from 20000 with 600 ms after his level, from 30000 the whole ones with it,
/// from 40000 the short ones with the any-order test's own timing.
#[test]
fn late_levels_line_by_line() {
    let mut orders = Vec::new();
    for (seed, steps) in late_levels() {
        orders.push((10_000 + seed, seed, steps.clone()));
        orders.push((40_000 + seed, seed, steps.clone()));
        orders.push((20_000 + seed, seed, past_the_look(steps)));
        orders.push((30_000 + seed, seed, past_the_look(steps_of(seed))));
    }
    play_in_lines(orders);
}

/// Order 41214, its speakers found at 0.90 and set to 0.37, unplugged inside the fade after a Stop: as drawn,
/// without the unplug, plugged in again in a new stream, and after a quit and a launch; then with a look after his level.
fn replugs() -> Vec<(u64, u64, Vec<Step>)> {
    let whole = steps_of(41_214);
    let gone = whole.iter().enumerate().position(|(at, step)| at > 27 && matches!(step, Step::Unplug(0))).unwrap();
    let back = gone + whole[gone..].iter().position(|step| matches!(step, Step::Plug(0, _))).unwrap();
    let his = whole.iter().rposition(|step| matches!(step, Step::DeviceLevel(0, level, _) if (*level - 0.37).abs() < 0.001)).unwrap();
    let mut stays = whole.clone();
    stays.remove(back);
    stays.remove(gone);
    let to = |steps: &[Step]| [&whole[..=gone], steps].concat();
    let after = [Step::Wait(1500), Step::Stop, Step::Wait(1500)];
    let streams = to(&[&[Step::Start, Step::Wait(1500), Step::Plug(0, false), Step::Wait(1500), Step::Default(0)][..], &after[..]].concat());
    let loud = to(&[&[Step::Start, Step::Master(100.0), Step::Wait(1500), Step::Plug(0, false)][..], &after[..]].concat());
    let quits = to(&[&[Step::Quit { held: false }, Step::Plug(0, false), Step::Wait(1500), Step::Start][..], &after[..]].concat());
    let picks = to(&[&[Step::Quit { held: false }, Step::Plug(0, false), Step::Default(0), Step::Wait(1500), Step::Start][..], &after[..]].concat());
    let mut orders = Vec::new();
    for (name, steps) in [whole.clone(), stays, streams, loud, quits, picks].into_iter().enumerate() {
        let mut looked = steps.clone();
        looked.insert(his + 1, Step::Wait(600));
        orders.push((50_000 + name as u64, 41_214, steps));
        orders.push((50_010 + name as u64, 41_214, looked));
    }
    // A copy plays on the speakers as he lowers them, and the stream ends with them unplugged at once.
    let plain = [Step::Switch(0, true), Step::Wait(1500), Step::DeviceLevel(0, 0.37, true), Step::Wait(600), Step::Stop];
    for (name, steps) in [
        &[Step::Wait(1500), Step::Stop, Step::Wait(1500)][..],
        &[Step::Unplug(0), Step::Wait(1500), Step::Plug(0, false), Step::Wait(1500), Step::Start, Step::Wait(1500)],
        &[Step::Unplug(0), Step::Start, Step::Wait(1500), Step::Plug(0, false), Step::Wait(1500), Step::Stop, Step::Wait(1500)],
        &[Step::Unplug(0), Step::Quit { held: false }, Step::Plug(0, false), Step::Wait(1500), Step::Start, Step::Wait(1500)],
        &[Step::Unplug(0), Step::Kill { held: false }, Step::Plug(0, false), Step::Wait(1500), Step::Start, Step::Wait(1500)],
    ].into_iter().enumerate() {
        orders.push((50_020 + name as u64, 41_214, [&plain[..], steps].concat()));
    }
    let neighbours = pulled_a_look_apart(&whole, gone);
    for (number, drawn, steps) in [mirrors(&plain), looks_before_his_pick(), neighbours, others(), started_in_a_fade(), a_look_after_the_start(), off_again(), back_on_his_own()].concat() {
        orders.push((number, drawn, steps.clone()));
        if number != 50_073 {
            orders.push((number + 100, drawn, steps));
        }
    }
    orders
}

/// Order 50002 with the speakers unplugged one look sooner, while it still streams, and one look later, after the level
/// was given back: replugged with no stream, then as 50002 in the next one. Each ends with that stream's Stop.
fn pulled_a_look_apart(whole: &[Step], gone: usize) -> Vec<(u64, u64, Vec<Step>)> {
    let stop = whole[..gone].iter().rposition(|step| matches!(step, Step::Stop)).unwrap();
    let sooner = [&whole[..stop], &[Step::Unplug(0), Step::Wait(600)], &whole[stop..gone]].concat();
    let later = [&whole[..gone], &[Step::Wait(1500), Step::Unplug(0)]].concat();
    let ends = [Step::Wait(1500), Step::Stop, Step::Wait(1500)];
    let still = [&[Step::Wait(1500), Step::Plug(0, false), Step::Wait(1500), Step::Start][..], &ends].concat();
    let streams = [&[Step::Start, Step::Wait(1500), Step::Plug(0, false), Step::Wait(1500), Step::Default(0)][..], &ends].concat();
    vec![
        (50_060, 41_214, [&sooner[..], &still[..]].concat()),
        (50_061, 41_214, [&later[..], &still[..]].concat()),
        (50_062, 41_214, [&sooner[..], &streams[..]].concat()),
        (50_063, 41_214, [&later[..], &streams[..]].concat()),
    ]
}

/// Order 582 with the AirPlay speaker on in both versions, so 0.9.4 has the silent output too before the kill; and a stream
/// with no speaker on that gets the computer's own output and loses it, by source and with or without a silent output.
fn others() -> Vec<(u64, u64, Vec<Step>)> {
    let whole = steps_of(582);
    let kill = whole.iter().rposition(|step| matches!(step, Step::Kill { held: true })).unwrap();
    let start = whole[..kill].iter().rposition(|step| matches!(step, Step::Start)).unwrap();
    let taken = [&whole[..start], &[Step::Switch(3, true)], &whole[start..kill], &[Step::Wait(1500)], &whole[kill..]].concat();
    // The rig begins with the speakers on.
    let off: Vec<Step> = (0..=4).map(|speaker| Step::Switch(speaker, false)).collect();
    let own = [
        Step::Default(0), Step::Wait(1500), Step::Start, Step::Switch(0, true), Step::Wait(1500), Step::Switch(0, false), Step::Wait(1500),
    ];
    let own = [&off[..], &own].concat();
    let mut rows = vec![(50_050, 582, taken)];
    rows.extend((50_070..50_074).map(|number| (number, 41_214, own.clone())));
    rows
}

/// The speakers found at 0.20 and set to 0.90 in the stream, unplugged while the copy plays and picked after the
/// replug, then left plugged in; the same with the unplug between the Stop and the next look, after the put-back, and in
/// the look of the Stop; and his level after a replug with no stream, without and with a quit before it, and with the
/// unplug in the stream and then a quit or a kill.
fn mirrors(plain: &[Step]) -> Vec<(u64, u64, Vec<Step>)> {
    let louder = [Step::DeviceLevel(0, 0.2, true), Step::Wait(600), Step::Switch(0, true), Step::Wait(1500), Step::DeviceLevel(0, 0.9, true), Step::Wait(600)];
    let ends = [Step::Stop, Step::Wait(1500)];
    let off = [Step::Unplug(0), Step::Wait(1500)];
    let back = [Step::Plug(0, false), Step::Wait(1500), Step::Default(0), Step::Wait(1500)];
    let his = [Step::Plug(0, false), Step::Wait(1500), Step::DeviceLevel(0, 0.5, true), Step::Wait(600), Step::Start, Step::Wait(1500), Step::Stop, Step::Wait(1500)];
    vec![
        (50_030, 41_214, [&louder[..], &[Step::Unplug(0), Step::Wait(1500)], &ends, &back].concat()),
        (50_031, 41_214, [&louder[..], &ends].concat()),
        (50_032, 41_214, [plain, &[Step::Unplug(0), Step::Wait(1500)], &his].concat()),
        (50_034, 41_214, [&louder[..], &[Step::Stop], &off, &back].concat()),
        (50_035, 41_214, [&louder[..], &ends, &off, &back].concat()),
        (50_036, 41_214, [&louder[..], &[Step::Unplug(0)], &ends, &back].concat()),
        (50_037, 41_214, [&plain[..4], &off, &[Step::Stop, Step::Quit { held: false }], &his].concat()),
        (50_038, 41_214, [&plain[..4], &off, &[Step::Stop, Step::Kill { held: false }], &his].concat()),
        (50_033, 41_214, [plain, &[Step::Unplug(0), Step::Quit { held: false }], &his].concat()),
    ]
}

/// The speakers found at 0.47 and set to 0.69 in the stream, which he stops and starts again well inside their 500 ms fade.
fn started_in_a_fade() -> Vec<(u64, u64, Vec<Step>)> {
    let steps = vec![
        Step::DeviceLevel(0, 0.47, true), Step::Wait(600), Step::Switch(0, true), Step::Wait(1500),
        Step::DeviceLevel(0, 0.69, true), Step::Wait(1500), Step::Stop, Step::Wait(100), Step::Start, Step::Wait(1500),
        Step::Stop, Step::Wait(1500),
    ];
    vec![(50_080, 41_214, steps)]
}

const ON_AND_OFF_AGAIN: std::ops::RangeInclusive<u64> = 50_082..=50_094;

/// A stream with no speaker on and the headset as his default, which he switches on and off again: at once, at five ages of
/// the app's last look, and 100 to 600 ms after the On. The 3000 ms after the Off are told in steps of 100, then he starts again.
fn off_again() -> Vec<(u64, u64, Vec<Step>)> {
    let off: Vec<Step> = (0..=4).map(|speaker| Step::Switch(speaker, false)).collect();
    let begins = [Step::Default(1), Step::Wait(1500), Step::Start];
    let ends = [&[Step::Switch(1, false)][..], &[Step::Wait(100); 30], &[Step::Start, Step::Wait(1500), Step::Stop]].concat();
    let waits = [(1500, 0), (1500, 600)].into_iter().chain((0..5).map(|n| (1500 + n * 100, 0))).chain((1..=6).map(|n| (1500, n * 100)));
    ON_AND_OFF_AGAIN.zip(waits).map(|(number, (before, on))| {
        let stays = if on > 0 { vec![Step::Wait(on)] } else { Vec::new() };
        (number, 41_214, [&off[..], &begins, &[Step::Wait(before), Step::Switch(1, true)], &stays[..], &ends[..]].concat())
    }).collect()
}

/// The speakers are his default and the only ones on, at 0.90 beside the headset's 0.31 and the desk's 0.64. They are unplugged
/// while it streams, come back, and he stops. In v0.9.4 (`default_output.rs`, `put_back`, `try_engage`; S469, S477) the unplug leaves
/// nothing to play on, so the app puts the smallest output left there, the desk, and the next start records that one.
fn back_on_his_own() -> Vec<(u64, u64, Vec<Step>)> {
    let begins = [Step::Switch(0, true), Step::Wait(1500), Step::Unplug(0), Step::Wait(1500)];
    let back = [Step::Plug(0, false), Step::Wait(1500)];
    let desk = [Step::Default(2), Step::Wait(1500)];
    let ends = [Step::Stop, Step::Wait(1500)];
    vec![
        // v0.9.4 ends on the desk on Windows and on Linux.
        (50_095, 41_214, [&begins[..], &back, &ends].concat()),
        // v0.9.4 ends on the desk on both: his pick ends the switch for that stream (`check`) and is left as it is.
        (50_096, 41_214, [&begins[..], &back, &desk, &ends].concat()),
        // v0.9.4 ends on the desk on both: his pick is the output the start after the replug records and the Stop puts back.
        (50_097, 41_214, [&begins[..], &desk, &back, &ends].concat()),
    ]
}

/// Order 592 with 600 ms, more than a look, right after the Start that 0.9.4 plays at once and ours a look later.
fn a_look_after_the_start() -> Vec<(u64, u64, Vec<Step>)> {
    let whole = steps_of(592);
    let start = whole.windows(2).position(|two| matches!(two, [Step::Start, Step::DeviceLevel(0, _, true)])).unwrap() + 1;
    vec![(50_081, 592, [&whole[..start], &[Step::Wait(600)], &whole[start..]].concat())]
}

/// Order 226, where he picks the desk just after the file is read and unplugs it at once: as drawn, with 600 and 3500 ms
/// before his pick, so 0.9.4 has looked, and with 3500 ms after it; and with the file readable from the start and the
/// stream begun just before his pick, without and with 3500 ms after it.
fn looks_before_his_pick() -> Vec<(u64, u64, Vec<Step>)> {
    let whole = steps_of(226);
    let pick = whole.windows(2).position(|two| matches!(two, [Step::Default(2), Step::Unplug(2)])).unwrap();
    assert!(whole[..pick].iter().any(|step| matches!(step, Step::ReadFile)));
    let ends = [Step::Stop, Step::Wait(1500)];
    let waits = |at: usize, ms: u64| [&whole[..at], &[Step::Wait(ms)], &whole[at..], &ends].concat();
    let start = whole[..pick].iter().rposition(|step| matches!(step, Step::Start)).unwrap();
    let mut readable = [&whole[..start], &whole[start + 1..pick], &[Step::Start], &whole[pick..], &ends].concat();
    for step in &mut readable {
        if matches!(step, Step::Quit { held: true }) {
            *step = Step::Quit { held: false };
        }
    }
    let unplug = readable.windows(2).position(|two| matches!(two, [Step::Default(2), Step::Unplug(2)])).unwrap() + 1;
    let waited = [&readable[..unplug], &[Step::Wait(3500)], &readable[unplug..]].concat();
    vec![
        (50_045, 226, waited),
        (50_044, 226, readable),
        (50_040, 226, [&whole[..], &ends].concat()),
        (50_041, 226, waits(pick, 600)),
        (50_042, 226, waits(pick, 3500)),
        (50_043, 226, waits(pick + 1, 3500)),
    ]
}

#[test]
fn replugged_line_by_line() {
    play_in_lines(replugs());
}

#[test]
fn a_wait_after_his_pick_or_start_line_by_line() {
    play_in_lines(replugs().into_iter().filter(|order| [50_045, 50_145, 50_081, 50_181].contains(&order.0)).collect());
}

#[test]
fn on_and_off_again_line_by_line() {
    let rows = |number: u64| ON_AND_OFF_AGAIN.contains(&number) || ON_AND_OFF_AGAIN.contains(&(number - 100));
    play_in_lines(replugs().into_iter().filter(|order| rows(order.0)).collect());
}

#[test]
fn started_in_a_fade_line_by_line() {
    play_in_lines(replugs().into_iter().filter(|order| [50_080, 50_180].contains(&order.0)).collect());
}

/// The order again in this version with the gate undone, by the same choices.
fn ungated(made: &str, order: &(u64, u64, Vec<Step>)) -> bool {
    CHOICES.set(made.lines().map(str::to_owned).collect());
    REPLAYS.set(true);
    undo_gate(true);
    let ended = catch_unwind(AssertUnwindSafe(|| walk_in_lines(order.0, order.1, order.2.clone())));
    undo_gate(false);
    REPLAYS.set(OLD);
    ended.is_ok()
}

fn play_in_lines(orders: Vec<(u64, u64, Vec<Step>)>) {
    let choices = PathBuf::from(std::env::var("RUNNER_TEMP").unwrap()).join("choices");
    std::fs::create_dir_all(&choices).unwrap();
    let next = AtomicUsize::new(0);
    let print = Mutex::new(());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(order) = orders.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (seed, drawn, steps) = order;
                    let kept = choices.join(seed.to_string());
                    let made = if OLD { std::fs::read_to_string(&kept).unwrap_or_default() } else { String::new() };
                    CHOICES.set(made.lines().map(str::to_owned).collect());
                    let ended = catch_unwind(AssertUnwindSafe(|| walk_in_lines(*seed, *drawn, steps.clone())));
                    let mut lines = LINES.take();
                    if !OLD {
                        let made: Vec<String> = CHOICES.take().into();
                        let made = made.join("\\n");
                        std::fs::write(&kept, &made).unwrap();
                        // The orders picked by number have no third column.
                        if std::env::var("AUDIOSYNC_SEEDS").unwrap_or_default().is_empty() {
                            let ended = ungated(&made, order);
                            lines.extend(LINES.take().into_iter().map(|line| format!("UNGATED {line}")));
                            if !ended {
                                lines.push(format!("LEVEL now order {seed} ends in a panic with the gate undone"));
                            }
                        }
                    }
                    let _print = print.lock().unwrap();
                    for line in lines {
                        println!("{line}");
                    }
                    if ended.is_err() {
                        println!("LEVEL {} order {seed} ends in a panic", env!("CARGO_PKG_VERSION"));
                    }
                }
            });
        }
    });
}
""" % ("true" if old else "false")
text += """
fn undo_gate(undone: bool) {
    %s
}
""" % ("let _ = undone;" if old else "crate::adapter::GATE_UNDONE.set(undone);")
with open(target, "w", encoding="utf-8", newline="") as file:
    file.write(text)
