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
    # A default that moves while only fades remain is held again until the next stream's look.
    "undo-wait-moved": [
        (CONTROLLER, "let left = (waits || waited) && switch", "let left = false && (waits || waited) && switch"),
    ],
    # What 0.9.4 forgets while only a speaker's own fade runs is held until that fade ends.
    "undo-fade-holds": [
        (CONTROLLER, "if left || ends && !switch.switched() {", "if left || false && ends {"),
        (CONTROLLER, "                self.put_back_apps(\"\", keep, !waits);\n", "                if waits {\n                    self.app_checked = Some(Instant::now());\n                } else {\n                    self.put_back_apps(\"\", false, true);\n                }\n"),
    ],
    # A pick an early look read is forgotten at the Stop, whatever still fades.
    "undo-early-stop": [
        (CONTROLLER, "&& (streams_system || !self.default_ended_early);", "&& (streams_system || self.default_ended_early || !self.default_ended_early);"),
    ],
    # The app gives the computer its output back louder than it found it.
    "undo-drop-level": [
        (CONTROLLER, "        } else if !whole_system {\n            switch.restore(endpoints.as_mut(), store.as_mut(), keep)\n", "        } else if !whole_system {\n            let lines = switch.restore(endpoints.as_mut(), store.as_mut(), keep);\n            if !lines.is_empty() && let Ok(Some(id)) = endpoints.default_id(Role::Console) {\n                let _ = self.driver.set_endpoint_level(&id, 0.95);\n            }\n            lines\n"),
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

for path, old, new in FAULTS[sys.argv[1]]:
    with open(path, encoding="utf-8", newline="") as file:
        text = file.read()
    if text.count(old) != 1:
        sys.exit(f"{path}: {text.count(old)} places for {old!r}")
    with open(path, "w", encoding="utf-8", newline="") as file:
        file.write(text.replace(old, new))
    print(f"{path}: {old!r} -> {new!r}")
