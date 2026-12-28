"""Puts one fault into the app before the random orders run (this branch only)."""
import sys

CONTROLLER = "desktop/src/audio/controller.rs"
FAULTS = {
    "none": [],
    "volume-first": [
        (CONTROLLER, "        if plays {\n            self.take_over_default();\n", "        if plays {\n            let now = self.driver.endpoint_volume(id).ok();\n            let now = now.map(|volume| f64::from(volume.level));\n            if let Some(level) = self.local_volumes.switched_on(id, now) {\n                let _ = self.driver.set_endpoint_level(id, level as f32);\n            }\n            self.take_over_default();\n"),
    ],
    "undo-silent-start": [
        ("desktop/src/adapter.rs", "} else if !pass.is_empty() {", "} else if self.enabled_count() > 0 {"),
        ("desktop/src/adapter.rs", "pass.is_disjoint(&on) && !connecting", "pass.is_disjoint(&on) && !connecting && on.is_empty()"),
    ],
    "undo-wait-counts": [
        (
            "desktop/src/audio/controller/device_volume.rs",
            "let running = self.session.is_some() || self.next_start.is_some();",
            "let running = self.session.is_some();",
        ),
    ],
    # The app reads a volume at its next look only, so no test tells the controller of one in a wait.
    "no-report": [
        ("desktop/src/audio/controller/own_master_tests.rs", "                    backend.set_output_level(SPEAKERS, level);\n                    backend.follow_volumes();\n                }\n                fade_ends(&mut backend, &fake);\n                assert!(backend.session.is_some());\n                speakers_at(&mut backend, moved.unwrap_or(0.5));\n", "                    backend.set_output_level(SPEAKERS, level);\n                                    }\n                fade_ends(&mut backend, &fake);\n                assert!(backend.session.is_some());\n                speakers_at(&mut backend, moved.unwrap_or(0.5));\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "                backend.set_output_level(SPEAKERS, his);\n                backend.follow_volumes();\n                backend.set_output_enabled(SPEAKERS, true).unwrap();\n", "                backend.set_output_level(SPEAKERS, his);\n                                backend.set_output_enabled(SPEAKERS, true).unwrap();\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "    backend.set_output_level(SPEAKERS, his);\n    backend.follow_volumes();\n    fade_ends(&mut backend, &fake);\n", "    backend.set_output_level(SPEAKERS, his);\n        fade_ends(&mut backend, &fake);\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "                            backend.set_output_level(SPEAKERS, level);\n                            backend.follow_volumes();\n                        }\n                        let before", "                            backend.set_output_level(SPEAKERS, level);\n                                                    }\n                        let before"),
    ],
    "undo-wait-counts-no-report": [
        (
            "desktop/src/audio/controller/device_volume.rs",
            "let running = self.session.is_some() || self.next_start.is_some();",
            "let running = self.session.is_some();",
        ),
        ("desktop/src/audio/controller/own_master_tests.rs", "                    backend.set_output_level(SPEAKERS, level);\n                    backend.follow_volumes();\n                }\n                fade_ends(&mut backend, &fake);\n                assert!(backend.session.is_some());\n                speakers_at(&mut backend, moved.unwrap_or(0.5));\n", "                    backend.set_output_level(SPEAKERS, level);\n                                    }\n                fade_ends(&mut backend, &fake);\n                assert!(backend.session.is_some());\n                speakers_at(&mut backend, moved.unwrap_or(0.5));\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "                backend.set_output_level(SPEAKERS, his);\n                backend.follow_volumes();\n                backend.set_output_enabled(SPEAKERS, true).unwrap();\n", "                backend.set_output_level(SPEAKERS, his);\n                                backend.set_output_enabled(SPEAKERS, true).unwrap();\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "    backend.set_output_level(SPEAKERS, his);\n    backend.follow_volumes();\n    fade_ends(&mut backend, &fake);\n", "    backend.set_output_level(SPEAKERS, his);\n        fade_ends(&mut backend, &fake);\n"),
        ("desktop/src/audio/controller/own_master_tests.rs", "                            backend.set_output_level(SPEAKERS, level);\n                            backend.follow_volumes();\n                        }\n                        let before", "                            backend.set_output_level(SPEAKERS, level);\n                                                    }\n                        let before"),
    ],
    # An output still owed counts as a stream's switch, so the next stream leaves his moved default alone.
    "undo-owed-output": [
        ("desktop/src/audio/default_output.rs", "!matches!(self.state, State::Off | State::Owed(_))", "!matches!(self.state, State::Off)"),
    ],
    # An output owed is forgotten at the first write the system refuses.
    # Each put-back of the default is written twice, which no level shows.
    "undo-one-write": [
        ("desktop/src/audio/default_output.rs", "            match moved(endpoints, &target, role) {\n", "            let _ = moved(endpoints, &target, role);\n            match moved(endpoints, &target, role) {\n"),
    ],
    "undo-owed-refused": [
        ("desktop/src/audio/default_output.rs", "                self.stay_owed(endpoints, lines)\n", "                lines\n"),
    ],
    # An app still to be put back stays the last stream's, so his move of one role counts as a pick against the next.
    "undo-owed-app": [
        ("desktop/src/audio/app_output.rs", "        self.taken_over.extend(runs.map(|app| app.exe.clone()));\n", "        let _ = runs;\n"),
    ],
    # The app hears of a change of the outputs at its next look only.
    "undo-drop-notice": [
        ("desktop/src/adapter.rs", "        self.audio.follow_outputs()\n", "        false\n"),
    ],
    # As the stream ends the default he put on the speakers goes to the desk.
    "undo-drop-pick": [
        ("desktop/src/audio/default_output.rs", "let target = if active {\n", "let desk = \"{0.0.0.00000000}.desk\";\n            let lost = previous.ends_with(\".speakers\") && listed.iter().flatten().any(|one| one.id == desk);\n            let target = if active && lost {\n                desk.to_owned()\n            } else if active {\n"),
    ],
    # The first Mute, pressed before the settings file read, is lost as in 0.9.4.
    "undo-mute-kept": [
        ("desktop/src/audio/controller/system_master.rs", "turned.map_or(position, |turned| position.min(turned))", "turned.map_or(position, |_| position)"),
    ],
    "undo-no-look": [
        (
            "desktop/src/adapter.rs",
            "        if !self.audio.master_is_system_volume() {\n            return false;\n        }\n        self.audio.follow_volumes();\n",
            "        self.audio.follow_volumes();\n",
        ),
    ],
    "undo-stays-on": [
        (
            "desktop/src/adapter.rs",
            "        self.airplay_unrestored.extend(self.audio.enabled_airplay());\n",
            "",
        ),
    ],
    "undo-9": [
        (CONTROLLER, "        self.recover_local_volumes(true);\n", ""),
    ],
    "undo-10": [
        ("desktop/src/audio/local_volume.rs", "*level < *now - SAME && kept.is_some_and(|kept| (kept - now).abs() < SAME)", "*level < *now - SAME && kept.is_none_or(|_| true)"),
    ],
    "undo-gives-way": [
        (CONTROLLER, "} else if !self.system_master.system_volume || self.unplugged && self.local_speaker_is_on()", "} else if self.unplugged && self.local_speaker_is_on()"),
    ],
    "count-waits": [
        ("desktop/src/audio/local_volume.rs", "            let level = level.unwrap_or(current);\n", "            let level = level.unwrap_or(current);\n            println!(\"SCENE waits, louder {}, {current} to {level}\", level > current + SAME);\n"),
    ],
    "late-file": [
        ("desktop/src/adapter.rs", "        self.master_unmute = Some(unmute.unmute_to());\n", ""),
        ("desktop/src/adapter.rs", "        if !self.view_restored {\n            self.master_unmute", "        if true {\n            self.master_unmute"),
        ("core/src/policy/master_mute.rs", "    pub fn at_most(&mut self, level: f64) {\n", "    pub fn at_most(&mut self, level: f64) {\n        let level = level.max(100.0);\n"),
        ("desktop/src/audio/controller/system_master.rs", "position.min(turned)", "position.max(turned)"),
    ],
    "back-on-a-drop": [
        (CONTROLLER, "!self.own_output_plays && self.speaker_is_on()", "!self.own_output_plays && self.can_be_heard()"),
    ],
    "undo-6": [
        ("desktop/src/audio/local_volume.rs", "        if !self.written.contains(id) && found", "        if false && !self.written.contains(id) && found"),
    ],
    "undo-7": [
        ("desktop/src/audio/local_volume.rs", "current.map_or(level, |current| level.min(current))", "level"),
    ],
    "undo-8": [
        ("desktop/src/adapter.rs", "        self.push_zone_volumes(&outputs.chain(airplay).collect::<Vec<_>>());\n", "        let _ = (outputs, airplay);\n"),
        ("desktop/src/adapter.rs", "        self.last_preset_id = saved.last_preset_id;\n", "        self.last_preset_id = saved.last_preset_id;\n        self.push_zone_volumes(&[]);\n"),
    ],
    "undo-11": [
        ("desktop/src/adapter.rs", "        self.push_zone_volumes(&outputs.chain(airplay).collect::<Vec<_>>());\n", "        let _ = (outputs, airplay);\n        self.push_zone_volumes(&[]);\n"),
    ],
    "10-db-louder": [
        (CONTROLLER, "let gain = if self.own_output_plays { 0.0 } else { gain };", "let gain = if self.own_output_plays { 0.0 } else { gain * 3.162_278 };"),
    ],
}

EXPECTED = {
    "undo-one-write": "MORE WRITES in every row whose default is put back once, and no louder row",
    "undo-owed-output": "D8b: an older fade, the source to an app, a move, the source back, the whole system; "
                        "a_default_moved_while_an_app_streams_in_a_fade_is_no_pick_against_the_whole_system",
    "undo-owed-refused": "refusal, every row whose refusal ends after the Stop; "
                         "a_call_begun_while_a_refused_output_is_owed_stays_where_it_is",
    "undo-owed-app": "A4: a, his own On, one app by its Console or Multimedia role, the desk off or on; "
                     "an_app_moved_by_one_role_before_a_fade_is_moved_again_by_its_next_stream",
}

if sys.argv[1] in EXPECTED:
    print(f"EXPECTED RED with {sys.argv[1]}: {EXPECTED[sys.argv[1]]}")
for path, old, new in FAULTS[sys.argv[1]]:
    with open(path, encoding="utf-8", newline="") as file:
        text = file.read()
    if text.count(old) != 1:
        sys.exit(f"{path}: {text.count(old)} places for {old!r}")
    with open(path, "w", encoding="utf-8", newline="") as file:
        file.write(text.replace(old, new))
    print(f"{path}: {old!r} -> {new!r}")
