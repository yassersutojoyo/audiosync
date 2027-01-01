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
    # The default and an app's output wait for every fade again, as before the wait went out.
    "undo-no-wait": [
        (CONTROLLER, "        let fading = self.last_session_fading();\n", "        let fading = !self.retiring.is_empty();\n"),
        (CONTROLLER, "            if self.last_session_fading() {\n                self.app_checked = None;\n", "            if !self.retiring.is_empty() {\n                self.app_checked = None;\n"),
    ],
    # Each put-back of the default is written twice, which no level shows.
    "undo-one-write": [
        ("desktop/src/audio/default_output.rs", "            match moved(endpoints, &target, role) {\n", "            let _ = moved(endpoints, &target, role);\n            match moved(endpoints, &target, role) {\n"),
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
    # Master starts out as the computer's own volume.
    "undo-own-master": [
        ("desktop/src/audio/controller/system_master.rs", "            system_volume: false,\n", "            system_volume: true,\n"),
    ],
    # An output whose copy can't start still counts as the session's speaker.
    "undo-failed-start": [
        ("desktop/src/adapter.rs", "        self.own_sound_on.remove(endpoint_id);\n", ""),
        ("desktop/src/adapter.rs", "                self.own_sound_on.remove(id);\n", "                let _ = id;\n"),
    ],
    # A failure is counted only once its own news is reached, after the news that stands before it.
    "undo-failure-first": [
        ("desktop/src/adapter.rs", "                self.own_sound_on.remove(id);\n", "                let _ = id;\n"),
    ],
    # An output back under a new ID stays counted under the old one.
    "undo-moved-id": [
        ("desktop/src/adapter.rs", "            self.own_sound_on.insert(to.to_owned());\n", "            self.own_sound_on.insert(from.to_owned());\n"),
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
    "undo-wait-counts": "50080 and 50180: the found 0.47 is written as the fade ends, under the start that waits for it",
    "undo-one-write": "MORE WRITES in every row whose default is put back once, and no louder row",
    "undo-no-wait": "the last Off: every row where 0.9.4 plays the computer's own sound over its found level; "
                    "a_stop_gives_the_default_back_while_an_earlier_switch_off_fades_and_the_level_after_it",
    "undo-own-master": "a_computer_muted_or_at_0_before_a_start_silences_no_other_speaker and "
                       "master_moves_every_speaker_and_no_volume_of_the_computer",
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
