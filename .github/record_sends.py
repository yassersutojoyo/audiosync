"""Notes every gain, volume and default the app sends, in order (this branch only)."""

EDITS = [
    ("desktop/src/audio/controller.rs", ["            playing.gain.set(gain);\n", "            session.equalizer.give_back(f64::from(gain), &playing.gain);\n"], "            #[cfg(test)]\n            crate::audio::mock::note_sent(&format!(\"gain {id}\"), f64::from(playing.gain.get()));\n"),
    ("desktop/src/audio/mock.rs", ["        self.start_gains.push((endpoint.id.clone(), gain.get()));\n"], "        note_sent(&format!(\"gain {}\", endpoint.id), f64::from(gain.get()));\n"),
    ("desktop/src/audio/mock.rs", ["    fn set_endpoint_level(&mut self, id: &str, level: f32) -> Result<(), BackendError> {\n"], "        note_sent(&format!(\"level {id}\"), f64::from(level));\n"),
    ("desktop/src/audio/default_output.rs", ["            self.calls.borrow_mut().push(format!(\"set {role:?} {id}\"));\n"], "            crate::audio::mock::note_sent(&format!(\"default {role:?} {id}\"), 0.0);\n"),
    ("desktop/src/audio/cast.rs", ["        self.master.set(gain_for_position(self.master_position));\n"], "        #[cfg(test)]\n        crate::audio::mock::note_sent(\"cast master\", gain_for_position(self.master_position));\n"),
    ("desktop/src/audio/cast.rs", ["            state.volumes.push(level);\n"], "            crate::audio::mock::note_sent(\"cast volume\", level);\n"),
    ("desktop/src/audio/cast.rs", ["            state.start_levels.push(level);\n", None], "            crate::audio::mock::note_sent(\"cast volume\", level.unwrap_or(0.0));\n"),
    ("desktop/src/audio/airplay.rs", ["            self.0.borrow_mut().calls.push(Call::MasterGain(gain));\n"], "            crate::audio::mock::note_sent(\"airplay master\", gain);\n"),
    ("desktop/src/audio/airplay.rs", ["                .push(Call::Volume(speaker_id(key), volume));\n"], "            crate::audio::mock::note_volume(volume);\n"),
    ("desktop/src/audio/airplay.rs", ["            state.calls.push(Call::Add {\n                id: id_of(device),\n                volume: options.volume,\n                delay: options.delay,\n            });\n"], "            crate::audio::mock::note_volume(options.volume);\n"),
]
RECORD = """
thread_local! {
    pub static SENT: std::cell::RefCell<Vec<(String, f64)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub fn note_sent(what: &str, gain: f64) {
    SENT.with_borrow_mut(|sent| sent.push((what.to_owned(), gain)));
}

pub fn note_volume(volume: audiosync_airplay::volume::Volume) {
    let gain = match volume {
        audiosync_airplay::volume::Volume::Db(db) => 10_f64.powf(db / 20.0),
        audiosync_airplay::volume::Volume::Muted => 0.0,
    };
    note_sent("airplay volume", gain);
}

"""

for path, places, note in EDITS:
    with open(path, encoding="utf-8", newline="") as file:
        text = file.read()
    here = [place for place in places if place and text.count(place) == 1]
    if not here and None in places:
        continue
    if len(here) != 1:
        raise SystemExit(f"{path}: no one place for {places!r}")
    with open(path, "w", encoding="utf-8", newline="") as file:
        file.write(text.replace(here[0], here[0] + note))
    print(f"{path}: {note.strip()!r}")
with open("desktop/src/audio/mock.rs", encoding="utf-8", newline="") as file:
    text = file.read()
tests = "\n#[cfg(test)]\nmod tests {\n"
if text.count(tests) != 1:
    raise SystemExit("mock.rs: no place for the record")
with open("desktop/src/audio/mock.rs", "w", encoding="utf-8", newline="") as file:
    file.write(text.replace(tests, RECORD + tests.lstrip("\n")))
