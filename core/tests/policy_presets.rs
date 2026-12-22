//! Speaker presets: contents, recall plan, the current-preset check, names
//! and the migration from groups (S251 to S254).

use audiosync_core::policy::presets::{
    LeftOff, Preset, PresetMember, PresetZone, RecallAction, RecallMember, RecallOther, RecallStep,
    Saved, Scene, SpeakerNow, current, from_stored, migrate, new_preset_name, presets_from_groups,
    recall_master, recall_plan, recall_zone_volumes, renamed_preset,
};
use audiosync_core::policy::system_volume::MasterModel;
use audiosync_core::policy::zones::{MemberKind, SavedGroup, Zone, Zones};
use audiosync_core::volume::{device_level, own_joining, row_move};

const GAINS: [f64; 10] = [3.0, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 3.5];

fn on(key: &str, volume: Option<f64>) -> SpeakerNow {
    SpeakerNow {
        key: key.to_owned(),
        volume,
    }
}

fn zones() -> Zones {
    Zones::from_stored([
        Zone {
            id: "z1".to_owned(),
            name: "Downstairs".to_owned(),
            members: vec!["lc:desk".to_owned(), "ap:kitchen".to_owned()],
            volume: 70.0,
            member_names: Default::default(),
        },
        Zone {
            id: "z2".to_owned(),
            name: "Den".to_owned(),
            members: vec!["cc:den".to_owned()],
            volume: 40.0,
            member_names: Default::default(),
        },
    ])
}

fn keys(preset: &Preset) -> Vec<&str> {
    preset
        .members
        .iter()
        .map(|member| member.key.as_str())
        .collect()
}

fn present(kind: MemberKind) -> RecallMember {
    RecallMember {
        kind,
        found: true,
        hidden: false,
        on: false,
        busy: false,
        offline: false,
        needs_airplay2: false,
        in_target: false,
        fixed_volume: false,
        has_volume: true,
    }
}

const OFF: RecallOther = RecallOther {
    on: false,
    reference: false,
};
const ON: RecallOther = RecallOther {
    on: true,
    reference: false,
};
const REFERENCE: RecallOther = RecallOther {
    on: true,
    reference: true,
};

// covers: S251
#[test]
fn a_preset_stores_on_set_volumes_master_and_gains_never_delays() {
    let zones = zones();
    let speakers = [
        on("ap:kitchen", Some(55.0)),
        on("lc:desk", Some(30.0)),
        on("ap:pair:5A1B", Some(80.0)),
    ];
    let scene = Scene {
        on: &speakers,
        zones: &zones,
        master: 90.0,
        master_model: MasterModel::InAppMaster,
        gains_db: [0.3, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 30.0],
    };
    let preset = Preset::capture("preset:1", "Evening", &scene);
    assert_eq!(
        preset,
        Preset {
            id: "preset:1".to_owned(),
            name: "Evening".to_owned(),
            members: vec![
                PresetMember {
                    key: "ap:kitchen".to_owned(),
                    volume: Some(55.0)
                },
                PresetMember {
                    key: "lc:desk".to_owned(),
                    volume: Some(30.0)
                },
                PresetMember {
                    key: "ap:pair:5A1B".to_owned(),
                    volume: Some(80.0)
                },
            ],
            zones: vec![PresetZone {
                id: "z1".to_owned(),
                volume: 70.0
            }],
            master: Some(90.0),
            gains_db: [0.5, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 12.0],
        },
        "list order, one zone volume per zone, gains on the controls' steps"
    );

    let stored = Preset {
        id: "p".to_owned(),
        name: "Loud".to_owned(),
        members: vec![
            PresetMember {
                key: "lc:desk".to_owned(),
                volume: Some(140.0),
            },
            PresetMember {
                key: "bt:x".to_owned(),
                volume: Some(10.0),
            },
            PresetMember {
                key: "lc:desk".to_owned(),
                volume: Some(20.0),
            },
            PresetMember {
                key: "ap:".to_owned(),
                volume: None,
            },
            PresetMember {
                key: "ap:kitchen".to_owned(),
                volume: Some(f64::NAN),
            },
        ],
        zones: vec![
            PresetZone {
                id: "z1".to_owned(),
                volume: -5.0,
            },
            PresetZone {
                id: "z1".to_owned(),
                volume: 50.0,
            },
        ],
        master: Some(f64::NAN),
        gains_db: [f64::NAN; 10],
    }
    .sanitized();
    assert_eq!(keys(&stored), ["lc:desk", "ap:kitchen"]);
    assert_eq!(
        stored
            .members
            .iter()
            .map(|member| member.volume)
            .collect::<Vec<_>>(),
        [Some(100.0), None]
    );
    assert_eq!(
        stored.zones,
        [PresetZone {
            id: "z1".to_owned(),
            volume: 0.0
        }]
    );
    assert_eq!((stored.master, stored.gains_db), (Some(100.0), [0.0; 10]));
}

// covers: S251, S290
#[test]
fn an_airplay_members_own_volume_may_pass_100() {
    let own = 100.0 / 0.63;
    let stored = Preset {
        id: "p".to_owned(),
        name: "Loud".to_owned(),
        members: vec![
            PresetMember {
                key: "ap:kitchen".to_owned(),
                volume: Some(own),
            },
            PresetMember {
                key: "lc:desk".to_owned(),
                volume: Some(140.0),
            },
            PresetMember {
                key: "ap:den".to_owned(),
                volume: Some(-3.0),
            },
        ],
        zones: Vec::new(),
        master: Some(63.0),
        gains_db: [0.0; 10],
    }
    .sanitized();
    assert_eq!(
        stored
            .members
            .iter()
            .map(|member| member.volume)
            .collect::<Vec<_>>(),
        [Some(own), Some(100.0), Some(0.0)]
    );
}

// covers: S251
#[test]
fn a_preset_keeps_at_most_one_cast_key() {
    let zones = zones();
    let speakers = [
        on("cc:den", Some(25.0)),
        on("lc:desk", Some(30.0)),
        on("cc:attic", Some(60.0)),
        on("cc:fixed-tv", None),
    ];
    let preset = Preset::capture(
        "p",
        "Casts",
        &Scene {
            on: &speakers,
            zones: &zones,
            master: 100.0,
            master_model: MasterModel::InAppMaster,
            gains_db: [0.0; 10],
        },
    );
    assert_eq!(keys(&preset), ["cc:den", "lc:desk"]);
    assert_eq!(preset.members[0].volume, Some(25.0), "a Cast own volume");
    let fixed = Preset::capture(
        "p",
        "Fixed",
        &Scene {
            on: &speakers[3..],
            zones: &zones,
            master: 100.0,
            master_model: MasterModel::InAppMaster,
            gains_db: [0.0; 10],
        },
    );
    assert_eq!(fixed.members[0].volume, None, "a fixed Cast has none");
}

// covers: S252
#[test]
fn recall_switches_on_exactly_the_stored_set() {
    let members = [
        RecallMember {
            on: true,
            ..present(MemberKind::Local)
        },
        present(MemberKind::AirPlay),
    ];
    let plan = recall_plan(&members, &[ON, OFF, REFERENCE, ON], true);
    assert_eq!(
        plan.action,
        RecallAction::Apply {
            start_streaming: false
        }
    );
    assert_eq!(plan.steps, [RecallStep::On, RecallStep::On]);
    assert_eq!(
        plan.switch_off,
        [true, false, false, true],
        "every other speaker goes off but the reference output"
    );
    assert_eq!(plan.set_volume, [true, true]);
    assert!(!plan.needs_notice());
    let off = recall_plan(&members, &[ON], false);
    assert_eq!(
        off.action,
        RecallAction::Apply {
            start_streaming: true
        }
    );
}

// covers: S252
#[test]
fn recall_names_a_pair_member_that_needs_airplay_2() {
    let members = [
        RecallMember {
            found: false,
            needs_airplay2: true,
            ..present(MemberKind::AirPlay2)
        },
        RecallMember {
            in_target: true,
            ..present(MemberKind::AirPlay2)
        },
        present(MemberKind::AirPlay2),
        present(MemberKind::AirPlay2),
        RecallMember {
            on: true,
            ..present(MemberKind::AirPlay2)
        },
    ];
    let plan = recall_plan(&members, &[], true);
    assert_eq!(
        plan.steps,
        [
            RecallStep::LeftOff(LeftOff::NeedsAirPlay2),
            RecallStep::LeftOff(LeftOff::InTarget),
            RecallStep::Waiting,
            RecallStep::Waiting,
            RecallStep::On,
        ],
        "the AirPlay 2 member already playing keeps playing; the others wait"
    );
    assert!(plan.needs_notice());
    let stopped = recall_plan(&members, &[], false);
    assert_eq!(
        stopped.steps[2..],
        [RecallStep::On, RecallStep::Waiting, RecallStep::Waiting]
    );
}

// covers: S252
#[test]
fn recall_names_hidden_and_unlisted_members() {
    let members = [
        RecallMember {
            hidden: true,
            ..present(MemberKind::Local)
        },
        RecallMember {
            found: false,
            ..present(MemberKind::AirPlay)
        },
        present(MemberKind::Local),
    ];
    let plan = recall_plan(&members, &[], true);
    assert_eq!(
        plan.steps,
        [
            RecallStep::LeftOff(LeftOff::Hidden),
            RecallStep::LeftOff(LeftOff::NotFound),
            RecallStep::On,
        ]
    );
    assert_eq!(plan.set_volume, [false, false, true]);
    assert!(plan.needs_notice());
}

// covers: S252
#[test]
fn recall_turns_on_one_cast_or_notes_it_busy() {
    let plan = recall_plan(
        &[present(MemberKind::Cast), present(MemberKind::Cast)],
        &[ON],
        true,
    );
    assert_eq!(plan.steps, [RecallStep::On, RecallStep::Ignored]);
    assert_eq!(plan.switch_off, [true], "a Cast speaker outside goes off");
    let busy = recall_plan(
        &[
            RecallMember {
                busy: true,
                ..present(MemberKind::Cast)
            },
            present(MemberKind::Local),
        ],
        &[],
        true,
    );
    assert_eq!(
        busy.steps,
        [RecallStep::LeftOff(LeftOff::Busy), RecallStep::On]
    );
    assert!(busy.needs_notice());
}

// covers: S252
#[test]
fn recall_notes_an_offline_cast_as_offline_not_busy() {
    let offline = RecallMember {
        busy: true,
        offline: true,
        ..present(MemberKind::Cast)
    };
    let plan = recall_plan(&[offline, present(MemberKind::Local)], &[], true);
    assert_eq!(
        plan.steps,
        [RecallStep::LeftOff(LeftOff::Offline), RecallStep::On]
    );
}

// covers: S252
#[test]
fn recall_skips_the_volume_of_a_fixed_cast() {
    let plan = recall_plan(
        &[
            RecallMember {
                fixed_volume: true,
                ..present(MemberKind::Cast)
            },
            RecallMember {
                has_volume: false,
                ..present(MemberKind::Local)
            },
            present(MemberKind::AirPlay),
        ],
        &[],
        true,
    );
    assert_eq!(plan.steps, [RecallStep::On; 3]);
    assert_eq!(plan.set_volume, [false, false, true]);
}

// covers: S252
#[test]
fn recall_with_no_member_present_changes_nothing() {
    let members = [
        RecallMember {
            found: false,
            ..present(MemberKind::Local)
        },
        RecallMember {
            busy: true,
            ..present(MemberKind::Cast)
        },
    ];
    let plan = recall_plan(&members, &[ON, ON], true);
    assert_eq!(plan.action, RecallAction::Nothing);
    assert_eq!(plan.switch_off, [false, false]);
    assert_eq!(plan.set_volume, [false, false]);
    assert!(plan.needs_notice(), "only the notice");
    assert_eq!(recall_plan(&[], &[ON], false).action, RecallAction::Nothing);

    // A deleted zone is skipped (P2).
    let preset = Preset {
        id: "p".to_owned(),
        name: "P".to_owned(),
        members: Vec::new(),
        zones: vec![
            PresetZone {
                id: "gone".to_owned(),
                volume: 10.0,
            },
            PresetZone {
                id: "z2".to_owned(),
                volume: 15.0,
            },
        ],
        master: Some(100.0),
        gains_db: [0.0; 10],
    };
    assert_eq!(recall_zone_volumes(&preset, &zones()), [("z2", 15.0)]);
}

fn evening(zones: &Zones) -> (Vec<SpeakerNow>, Preset) {
    let speakers = vec![on("lc:desk", Some(30.0)), on("cc:den", None)];
    let preset = Preset::capture(
        "preset:1",
        "Evening",
        &Scene {
            on: &speakers,
            zones,
            master: 80.0,
            master_model: MasterModel::InAppMaster,
            gains_db: GAINS,
        },
    );
    (speakers, preset)
}

// covers: S253
#[test]
fn any_change_breaks_the_match() {
    let zones = zones();
    let (speakers, preset) = evening(&zones);
    let scene = |on: &[SpeakerNow], zones: &Zones, master: f64, gains: [f64; 10]| {
        preset.is_current(&Scene {
            on,
            zones,
            master,
            master_model: MasterModel::InAppMaster,
            gains_db: gains,
        })
    };
    assert!(scene(&speakers, &zones, 80.0, GAINS));
    let reversed: Vec<SpeakerNow> = speakers.iter().rev().cloned().collect();
    assert!(scene(&reversed, &zones, 80.0, GAINS), "order is ignored");

    let mut more = speakers.clone();
    more.push(on("ap:kitchen", Some(50.0)));
    assert!(!scene(&more, &zones, 80.0, GAINS), "a speaker switched on");
    assert!(
        !scene(&speakers[..1], &zones, 80.0, GAINS),
        "one switched off"
    );
    let mut slider = speakers.clone();
    slider[0].volume = Some(30.5);
    assert!(!scene(&slider, &zones, 80.0, GAINS), "an own volume");
    assert!(!scene(&speakers, &zones, 79.0, GAINS), "the master");
    let mut band = GAINS;
    band[4] += 0.5;
    assert!(!scene(&speakers, &zones, 80.0, band), "a band");
    let mut zone_moved = zones.clone();
    zone_moved.set_volume("z1", 71.0);
    assert!(!scene(&speakers, &zone_moved, 80.0, GAINS), "a zone volume");
    let mut zone_gone = zones.clone();
    zone_gone.delete("z2");
    zone_gone.delete("z1");
    assert!(
        scene(&speakers, &zone_gone, 80.0, GAINS),
        "a deleted zone is ignored (P2)"
    );
}

// covers: S253
#[test]
fn preamp_and_a_fixed_cast_volume_do_not_break_the_match() {
    let zones = zones();
    let (mut speakers, preset) = evening(&zones);
    speakers[1].volume = Some(12.0);
    assert!(preset.is_current(&Scene {
        on: &speakers,
        zones: &zones,
        master: 80.0,
        master_model: MasterModel::InAppMaster,
        gains_db: GAINS,
    }));

    let quiet = Preset {
        id: "preset:2".to_owned(),
        name: "Same".to_owned(),
        ..preset.clone()
    };
    let list = [preset.clone(), quiet];
    let scene = Scene {
        on: &speakers,
        zones: &zones,
        master: 80.0,
        master_model: MasterModel::InAppMaster,
        gains_db: GAINS,
    };
    assert_eq!(
        current(&list, &scene).map(|found| found.id.as_str()),
        Some("preset:1"),
        "two matches: the first in list order"
    );
    assert_eq!(current(&list[..0], &scene), None);
}

// covers: S254, S150
#[test]
fn preset_names_follow_the_group_name_rules() {
    let label = |n: usize| format!("Preset {n}");
    assert_eq!(
        new_preset_name("  Evening ", &["Preset 1"], label),
        "Evening"
    );
    assert_eq!(new_preset_name("", &[] as &[&str], label), "Preset 1");
    assert_eq!(new_preset_name(" ", &["Morning"], label), "Preset 2");
    assert_eq!(new_preset_name("", &["A", "Preset 3"], label), "Preset 4");
    assert_eq!(renamed_preset("Evening", "  "), "Evening");
    assert_eq!(renamed_preset("Evening", " Night "), "Night");
}

fn group<'a>(id: &'a str, name: &'a str, members: &'a [String]) -> SavedGroup<'a> {
    SavedGroup { id, name, members }
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|key| (*key).to_owned()).collect()
}

fn volume(key: &str) -> Option<f64> {
    match key {
        "lc:desk" => Some(30.0),
        "ap:kitchen" => Some(55.0),
        _ => None,
    }
}

// covers: S254, S248
#[test]
fn an_overlapping_group_becomes_a_preset_with_its_full_members() {
    let first = strings(&["lc:desk", "ap:kitchen"]);
    let second = strings(&["ap:kitchen", "cc:den", "cc:attic", "lc:usb"]);
    let alone = strings(&["ap:office"]);
    let groups = [
        group("g1", "Downstairs", &first),
        group("g2", "Group 2", &second),
        group("g3", "Office", &alone),
        group("g4", "Empty", &[]),
        group("", "No zone", &[]),
    ];
    let zones = zones();
    let saved = Saved {
        zones: &zones,
        volume: &volume,
        master: 75.0,
        gains_db: GAINS,
    };
    let presets = presets_from_groups(&groups, &saved);
    assert_eq!(
        presets.len(),
        1,
        "only the group that lost a member, never an empty one"
    );
    let preset = &presets[0];
    assert_eq!(
        (preset.id.as_str(), preset.name.as_str()),
        ("g2", "Group 2")
    );
    assert_eq!(
        keys(preset),
        ["ap:kitchen", "cc:den", "lc:usb"],
        "group order, the first Cast key only"
    );
    assert_eq!(
        preset
            .members
            .iter()
            .map(|member| member.volume)
            .collect::<Vec<_>>(),
        [Some(55.0), None, None]
    );
    assert_eq!(
        preset.zones,
        [
            PresetZone {
                id: "z1".to_owned(),
                volume: 70.0
            },
            PresetZone {
                id: "z2".to_owned(),
                volume: 40.0
            },
        ]
    );
    assert_eq!((preset.master, preset.gains_db), (Some(75.0), GAINS));
}

// covers: S254
#[test]
fn migrating_presets_twice_changes_nothing() {
    let first = strings(&["lc:desk"]);
    let second = strings(&["lc:desk", "ap:kitchen"]);
    let groups = [group("g1", "A", &first), group("g2", "B", &second)];
    let zones = zones();
    let saved = Saved {
        zones: &zones,
        volume: &volume,
        master: 100.0,
        gains_db: [0.0; 10],
    };
    let once = migrate(false, &groups, &saved).expect("not marked yet");
    assert_eq!(once.len(), 1);
    assert_eq!(
        migrate(false, &groups, &saved),
        Some(once.clone()),
        "cut short before the mark: the same result"
    );
    assert_eq!(migrate(true, &groups, &saved), None);
    assert_eq!(from_stored(once.clone()), once);
    assert_eq!(from_stored([once[0].clone(), once[0].clone()]).len(), 1);

    let mut renamed = once[0].clone();
    renamed.rename_key("ap:kitchen", "ap:native:AABBCCDDEE01");
    assert_eq!(keys(&renamed), ["lc:desk", "ap:native:AABBCCDDEE01"]);
    renamed.rename_key("lc:desk", "ap:native:AABBCCDDEE01");
    assert_eq!(keys(&renamed), ["ap:native:AABBCCDDEE01"]);
}

// covers: S251, S252, S253
#[test]
fn a_preset_never_stores_sets_or_compares_the_system_volume() {
    use MasterModel::{InAppMaster, StandInGain, SystemVolume};
    let zones = zones();
    let speakers = [on("lc:desk", Some(30.0))];
    let scene = |master_model, master| Scene {
        on: &speakers,
        zones: &zones,
        master,
        master_model,
        gains_db: GAINS,
    };
    let saved = |model| Preset::capture("p", "P", &scene(model, 80.0));
    assert_eq!(saved(SystemVolume).master, None);
    for own in [InAppMaster, StandInGain] {
        // Saved, recalled, the master the recall sets, whether the master counts in the match.
        for (from, to, set, counts) in [
            (own, own, Some(80.0), true),
            (own, SystemVolume, None, false),
            (SystemVolume, own, None, false),
            (SystemVolume, SystemVolume, None, false),
        ] {
            let preset = saved(from);
            let pair = format!("{from:?} to {to:?}");
            assert_eq!(recall_master(&preset, to), set, "{pair}");
            assert!(preset.is_current(&scene(to, 80.0)), "{pair}");
            assert_eq!(preset.is_current(&scene(to, 79.0)), !counts, "{pair}");
        }
    }
    let kept = saved(InAppMaster).sanitized();
    assert_eq!(kept.master, Some(80.0), "it stays in the file");
    assert_eq!(saved(SystemVolume).sanitized().master, None);
}

/// A preset that stores zone z1 at 50 and z2 at 20.
fn zoned_preset(members: &[(&str, Option<f64>)]) -> Preset {
    let zone = |id: &str, volume| PresetZone {
        id: id.to_owned(),
        volume,
    };
    Preset {
        id: "p".to_owned(),
        name: "P".to_owned(),
        members: members
            .iter()
            .map(|&(key, volume)| PresetMember {
                key: key.to_owned(),
                volume,
            })
            .collect(),
        zones: vec![zone("z1", 50.0), zone("z2", 20.0)],
        master: None,
        gains_db: GAINS,
    }
}

fn own_volumes(preset: &Preset) -> Vec<Option<f64>> {
    preset.members.iter().map(|member| member.volume).collect()
}

/// One speaker, its zones and a preset saved with it on, edited as a host does.
#[derive(Clone)]
struct House {
    key: &'static str,
    own: f64,
    zones: Zones,
    preset: Preset,
}

impl House {
    /// `key` at `own` in z1 at `volume`, beside z2 at `other`, and saved so.
    fn saved(key: &'static str, own: f64, volume: f64, other: f64) -> House {
        let zone = |id: &str, members: Vec<String>, volume| Zone {
            id: id.to_owned(),
            name: id.to_owned(),
            members,
            volume,
            member_names: Default::default(),
        };
        let zones = Zones::from_stored([
            zone("z1", vec![key.to_owned()], volume),
            zone("z2", vec!["lc:porch".to_owned()], other),
        ]);
        let on = [on(key, Some(own)), on("lc:porch", Some(100.0))];
        let scene = Scene {
            on: &on,
            zones: &zones,
            master: 100.0,
            master_model: MasterModel::InAppMaster,
            gains_db: GAINS,
        };
        let preset = Preset::capture("p", "P", &scene);
        House {
            key,
            own,
            zones,
            preset,
        }
    }

    fn edit(&mut self, edit: impl FnOnce(&mut Zones)) {
        let before = self.zones.clone();
        edit(&mut self.zones);
        let volume = |zone: Option<&Zone>| zone.map_or(100.0, |zone| zone.volume);
        for moved in self.zones.moved_since(&before) {
            let heard = device_level(self.own, volume(moved.from));
            self.own = own_joining(heard, volume(moved.to));
            self.preset.zone_changed(&moved);
        }
    }

    fn heard(&self) -> f64 {
        let zone = self.zones.zone_of(self.key);
        device_level(self.own, zone.map_or(100.0, |zone| zone.volume))
    }

    fn stored_own(&self) -> f64 {
        self.preset.members[0].volume.expect("saved with one")
    }

    /// The level a recall plays the speaker at.
    fn recalled(&self) -> f64 {
        let zone = self.zones.zone_of(self.key).map_or(100.0, |zone| {
            let stored = self.preset.zones.iter().find(|kept| kept.id == zone.id);
            stored.map_or(zone.volume, |kept| kept.volume)
        });
        device_level(self.stored_own(), zone)
    }
}

const TABLE_ZONES: [f64; 4] = [0.0, 10.0, 50.0, 100.0];
const TABLE_ROWS: [f64; 4] = [0.0, 5.0, 50.0, 100.0];

/// Every zone volume and row of the table: a local output whose own volume is
/// the row, and a network speaker whose row was moved there in the zone.
fn table() -> Vec<(&'static str, f64, f64)> {
    let mut cases = Vec::new();
    for zone in TABLE_ZONES {
        for row in TABLE_ROWS {
            cases.push(("lc:desk", row, zone));
            for key in ["ap:kitchen", "cc:den"] {
                let own = row_move(row, zone).map_or(row, |moved| moved.own_position);
                cases.push((key, own, zone));
            }
        }
    }
    cases
}

/// Slack for the arithmetic of a preset's Cast level.
const SLACK: f64 = 1e-9;

// covers: S521
#[test]
fn no_way_out_of_a_zone_or_into_one_plays_a_speaker_louder() {
    for (key, own, volume) in table() {
        for other in TABLE_ZONES {
            let saved = House::saved(key, own, volume, other);
            let case = format!("{key} at {own} in a zone at {volume}, the other at {other}");
            let heard = saved.heard();
            assert_eq!(saved.recalled(), heard, "{case}");
            let quieter = |house: &House, how: &str| {
                assert!(house.heard() <= heard, "{how}: {case}: {}", house.heard());
                assert!(
                    house.recalled() <= heard + SLACK,
                    "{how}, recalled: {case}: {}",
                    house.recalled()
                );
            };

            let mut out = saved.clone();
            out.edit(|zones| {
                zones.remove_speaker(key);
            });
            quieter(&out, "taken out");
            assert_eq!(out.heard(), heard, "taken out: {case}");
            let mut back = out.clone();
            back.edit(|zones| {
                zones.move_speaker(key, "z1");
            });
            quieter(&back, "taken out and put back");
            if own <= 100.0 && volume > 0.0 {
                assert!((back.own - own).abs() < 1.0, "{case}: {}", back.own);
                let stored = back.stored_own();
                assert!((stored - own).abs() < 1.0, "{case}: preset {stored}");
            }

            let mut moved = saved.clone();
            moved.edit(|zones| {
                zones.move_speaker(key, "z2");
            });
            quieter(&moved, "moved");
            if heard <= other {
                assert!((moved.heard() - heard).abs() < SLACK, "moved: {case}");
            }

            for (mut deleted, how) in [(saved.clone(), "deleted"), (out, "taken out, deleted")] {
                deleted.edit(|zones| {
                    zones.delete("z1");
                });
                deleted.preset.zones.retain(|zone| zone.id != "z1");
                quieter(&deleted, how);
                let left = deleted.recalled();
                assert!((left - heard).abs() < SLACK, "{how}: {case}: {left}");
            }

            let mut deleted = saved.clone();
            deleted.zones.delete("z1");
            deleted.own = heard;
            deleted.preset.read_left_zones(&deleted.zones);
            quieter(&deleted, "its zone deleted before");
            let left = deleted.recalled();
            assert!((left - heard).abs() < SLACK, "deleted: {case}: {left}");

            // Before S521 only an own volume above 100 told that a speaker had left.
            if own > 100.0 {
                let mut older = saved.clone();
                older.zones.remove_speaker(key);
                older.zones.delete("z2");
                older.own = heard;
                older.preset.read_left_zones(&older.zones);
                quieter(&older, "taken out before, then the other zone deleted");
            }
        }
    }
}

// covers: S521
#[test]
fn a_speaker_put_back_in_its_zone_ten_times_keeps_its_row() {
    let mut house = House::saved("lc:desk", 50.0, 10.0, 100.0);
    for _ in 0..10 {
        house.edit(|zones| {
            zones.remove_speaker("lc:desk");
        });
        house.edit(|zones| {
            zones.move_speaker("lc:desk", "z1");
        });
    }
    assert!((house.own - 50.0).abs() < 1e-6, "{}", house.own);
    assert!((house.stored_own() - 50.0).abs() < 1e-6);
}

// covers: S521
#[test]
fn a_speaker_joining_a_zone_takes_its_level_along_up_to_100() {
    assert_eq!(own_joining(5.0, 10.0), 50.0);
    assert_eq!(own_joining(50.0, 10.0), 100.0, "it plays at 10");
    assert_eq!(own_joining(30.0, 100.0), 30.0);
    assert_eq!(own_joining(30.0, 0.0), 30.0, "nothing plays there");
    for level in 0..=1000 {
        for zone in 1..=100 {
            let (level, zone) = (f64::from(level) / 7.0, f64::from(zone));
            let own = own_joining(level, zone);
            let now = device_level(own, zone);
            assert!(own <= 100.0 && now <= level, "{level} in {zone}: {now}");
        }
    }
}

fn zone_ids(preset: &Preset) -> Vec<&str> {
    preset.zones.iter().map(|zone| zone.id.as_str()).collect()
}

// covers: S521
#[test]
fn a_zone_the_preset_doesnt_store_leaves_its_own_volumes_alone() {
    let members = [("ap:kitchen", Some(160.0)), ("cc:den", None)];
    let mut preset = Preset {
        zones: Vec::new(),
        ..zoned_preset(&members)
    };
    let before = zones();
    let mut after = before.clone();
    after.remove_speaker("ap:kitchen");
    after.move_speaker("cc:den", "z1");
    for moved in after.moved_since(&before) {
        preset.zone_changed(&moved);
    }
    assert_eq!(own_volumes(&preset), [Some(160.0), None]);
}

// covers: S251, S521
#[test]
fn a_zone_deleted_before_goes_into_an_older_presets_own_volumes_once() {
    let mut house = House::saved("lc:desk", 50.0, 10.0, 100.0);
    house.zones.delete("z1");
    house.preset.read_left_zones(&house.zones);
    assert_eq!(house.recalled(), 5.0, "as it was heard, not 50");
    assert_eq!(zone_ids(&house.preset), ["z2"]);
    let porch = house.preset.members[1].volume;
    assert_eq!(porch, Some(100.0), "z2 holds it");
    house.preset.read_left_zones(&house.zones);
    assert_eq!(house.recalled(), 5.0, "once, not at every load");

    // Held by a zone the preset doesn't store, so it wasn't in it at the save.
    let mut preset = zoned_preset(&[("lc:desk", Some(40.0)), ("ap:attic", Some(300.0))]);
    let hall = Zone {
        id: "z3".to_owned(),
        name: "Hall".to_owned(),
        members: vec!["lc:desk".to_owned()],
        volume: 100.0,
        member_names: Default::default(),
    };
    preset.read_left_zones(&Zones::from_stored([hall]));
    assert_eq!(
        own_volumes(&preset),
        [Some(8.0), Some(60.0)],
        "at the lowest of the two that are gone"
    );
    assert!(preset.zones.is_empty(), "{:?}", preset.zones);
}

// covers: S251, S521
#[test]
fn a_speaker_that_left_a_zone_that_stays_is_read_at_it_when_another_is_gone() {
    let mut house = House::saved("ap:kitchen", 500.0, 10.0, 50.0);
    house.zones.remove_speaker("ap:kitchen");
    house.zones.delete("z2");
    house.preset.read_left_zones(&house.zones);
    assert_eq!(house.recalled(), 50.0, "as it was heard, not 100");
    let porch = house.preset.members[1].volume;
    assert_eq!(porch, Some(50.0), "at the one that is gone");
    assert_eq!(zone_ids(&house.preset), ["z1"]);
}

// covers: S251, S521
#[test]
fn an_older_presets_own_volume_above_100_is_read_at_its_lowest_zone_volume() {
    let members = [
        ("ap:kitchen", Some(160.0)),
        ("ap:study", Some(300.0)),
        ("ap:attic", Some(100.0)),
        ("cc:bar", None),
    ];
    let mut preset = zoned_preset(&members);
    preset.read_left_zones(&zones());
    let read = [Some(160.0), Some(60.0), Some(100.0), None];
    assert_eq!(own_volumes(&preset), read, "z1 still holds the kitchen");
    assert_eq!(zone_ids(&preset), ["z1", "z2"], "both still exist");
    preset.read_left_zones(&zones());
    assert_eq!(own_volumes(&preset), read, "the same at every load");

    let mut alone = Preset {
        zones: Vec::new(),
        ..zoned_preset(&members)
    };
    let saved = own_volumes(&alone);
    alone.read_left_zones(&zones());
    assert_eq!(own_volumes(&alone), saved, "it played at 100 in no zone");
}
