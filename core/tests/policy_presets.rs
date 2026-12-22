//! Speaker presets: contents, recall plan, the current-preset check, names
//! and the migration from groups (S251 to S254).

use audiosync_core::policy::presets::{
    FOLDED_ZONE, LeftOff, Preset, PresetMember, PresetZone, RecallAction, RecallMember,
    RecallOther, RecallStep, Saved, Scene, SpeakerNow, current, folded_row, from_stored, migrate,
    new_preset_name, presets_from_groups, recall_master, recall_plan, recall_zone_volumes,
    renamed_preset, stays_off,
};
use audiosync_core::policy::system_volume::{
    Arrival, Before, Level, Lower, Master, MasterModel, SavedMaster, master_after_older,
    master_for_gain, master_for_older, others_position, position_db,
};
use audiosync_core::policy::zones::{MemberKind, SavedGroup, Zone, Zones};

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
            zones: vec![
                PresetZone {
                    id: "z1".to_owned(),
                    volume: 70.0
                },
                PresetZone {
                    id: FOLDED_ZONE.to_owned(),
                    volume: 90.0
                }
            ],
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

// covers: S251, S252, S253, S516
#[test]
fn a_preset_saved_on_the_system_volume_has_a_master_for_older_versions_only() {
    use MasterModel::{InAppMaster, SystemVolume};
    let zones = zones();
    let speakers = [on("lc:desk", Some(30.0))];
    let scene = |master_model, master| Scene {
        on: &speakers,
        zones: &zones,
        master,
        master_model,
        gains_db: GAINS,
    };
    // Volume 20 with the others at 15, and one saved while they were silent.
    for heard in [15.0, 0.0] {
        let saved = Preset::capture("p", "P", &scene(SystemVolume, 20.0));
        let mut saved = saved.with_master_for_older(heard).sanitized();
        assert_eq!(saved.master, Some(heard), "an older version recalls it");
        assert_eq!(saved.held_at(), None);
        for model in [SystemVolume, InAppMaster] {
            assert_eq!(recall_master(&saved, model), None);
            assert!(saved.is_current(&scene(model, 90.0)));
            assert!(!stays_off(model, saved.master, saved.held_at(), false));
        }
        let rows = saved.members.clone();
        saved.fold_master(100.0, None, &zones);
        assert!(saved.is_folded());
        assert_eq!(saved.members, rows, "its rows go with no master");
    }
    let own = Preset::capture("p", "P", &scene(InAppMaster, 80.0));
    assert_eq!(own.clone().with_master_for_older(15.0), own);
}

/// A preset saved at master `saved_at`: the desk and the kitchen in zone z1
/// at 50, the study and a Cast speaker alone.
fn old_preset(saved_at: f64) -> Preset {
    let member = |key: &str, volume| PresetMember {
        key: key.to_owned(),
        volume,
    };
    Preset {
        id: "p".to_owned(),
        name: "P".to_owned(),
        members: vec![
            member("lc:desk", Some(40.0)),
            member("ap:kitchen", Some(160.0)),
            member("ap:study", Some(80.0)),
            member("cc:bar", None),
        ],
        zones: vec![PresetZone {
            id: "z1".to_owned(),
            volume: 50.0,
        }],
        master: Some(saved_at),
        gains_db: GAINS,
    }
}

// covers: S516
#[test]
fn an_old_preset_gives_up_what_its_master_was_below_the_last_one() {
    // 200 log10(50 / 25) steps of the device level.
    let cut = 60.206;
    let folded = |saved_at, old_master| {
        let mut preset = old_preset(saved_at);
        assert!(!preset.is_folded());
        preset.fold_master(old_master, None, &zones());
        assert_eq!(preset.master, Some(saved_at), "for an older version");
        assert!(preset.is_folded());
        let again = preset.clone();
        preset.fold_master(old_master, None, &zones());
        assert_eq!(preset, again, "only once");
        let rows: Vec<_> = preset.members.iter().map(|member| member.volume).collect();
        assert_eq!(rows[3], None);
        [rows[0], rows[1], rows[2]].map(Option::unwrap)
    };
    let near = |rows: [f64; 3], wanted: [f64; 3]| {
        let mut pairs = rows.iter().zip(wanted);
        assert!(pairs.all(|(a, b)| (a - b).abs() < 0.01), "{rows:?}");
    };
    let same = [40.0, 160.0, 80.0];
    assert_eq!(folded(50.0, 50.0), same);
    assert_eq!(folded(100.0, 50.0), same, "never raised");
    // Level 80 in a zone at 50 is an own volume of 160.
    let below = [20.0, (80.0 - cut) * 2.0, 80.0 - cut];
    near(folded(25.0, 50.0), below);
    near(folded(50.0, 0.0), below);
    assert_eq!(folded(0.0, 50.0), [0.0; 3]);
    assert_eq!(folded(0.0, 0.0), [0.0; 3]);
    assert_eq!(folded(100.0, 0.0), same);
    assert_eq!(folded_row(true, 60.0, 100.0, 25.0, 50.0), 0.0, "never 1");
}

// covers: S251, S252, S253, S516
#[test]
fn a_folded_preset_goes_with_the_master_its_rows_were_folded_for() {
    use MasterModel::{InAppMaster, SystemVolume};
    let mut zones = zones();
    zones.set_volume("z1", 50.0);
    let mut preset = old_preset(25.0);
    preset.fold_master(50.0, None, &zones);
    let preset = preset.sanitized();
    assert_eq!(recall_master(&preset, InAppMaster), Some(50.0));
    assert_eq!(recall_master(&preset, SystemVolume), None);
    let volumes = recall_zone_volumes(&preset, &zones);
    assert_eq!(volumes, [("z1", 50.0)], "the mark is no zone");
    let on_now: Vec<_> = preset
        .members
        .iter()
        .map(|member| on(&member.key, member.volume))
        .collect();
    let scene = |master| Scene {
        on: &on_now,
        zones: &zones,
        master,
        master_model: InAppMaster,
        gains_db: preset.gains_db,
    };
    assert!(preset.is_current(&scene(50.0)));
    assert!(!preset.is_current(&scene(25.0)));

    // Saved again by an older version, which stores the zones of now.
    let saved_again = Preset {
        zones: old_preset(10.0).zones,
        master: Some(10.0),
        ..preset.clone()
    };
    assert!(!saved_again.is_folded());
}

// covers: S516
#[test]
fn a_preset_from_master_0_leaves_a_speaker_without_a_volume_of_its_own_off() {
    use MasterModel::{InAppMaster, SystemVolume};
    let off = |saved_at, model, has_row| {
        let mut preset = old_preset(saved_at);
        preset.fold_master(30.0, None, &zones());
        stays_off(model, preset.master, preset.held_at(), has_row)
    };
    for model in [SystemVolume, InAppMaster] {
        assert!(off(0.0, model, false), "{model:?}");
        assert!(!off(0.0, model, true), "{model:?}: its row is 0");
        assert!(!off(10.0, model, false), "{model:?}");
    }
    let own = |model| stays_off(model, Some(0.0), Some(0.0), false);
    assert!(own(SystemVolume) && !own(InAppMaster), "a master it sets");
    assert!(!stays_off(SystemVolume, None, None, false));
}

/// The table's default output, another output and a network speaker.
const TABLE: [&str; 3] = ["lc:default", "lc:other", "ap:network"];

/// The default output's own row before the update.
const LIVE_ROW: f64 = 60.0;

const ZERO: Level = Level {
    position: 0.0,
    db: -65.25,
};

fn level(db: f64) -> Level {
    Level {
        position: master_for_gain(db) / 100.0,
        db,
    }
}

fn table_preset(master: Option<f64>, row: f64) -> Preset {
    let members = TABLE.map(|key| PresetMember {
        key: key.to_owned(),
        volume: Some(row),
    });
    Preset {
        members: members.to_vec(),
        zones: Vec::new(),
        master,
        ..old_preset(0.0)
    }
}

/// How loud a recall plays each speaker of [`TABLE`], in dB: the default
/// output at `volume`, with the master at `on_it` there and at `on_others`
/// on the rest.
fn heard(preset: &Preset, volume: f64, on_it: f64, on_others: f64) -> [f64; 3] {
    let rows: Vec<f64> = preset.members.iter().flat_map(|m| m.volume).collect();
    let network = if rows[2] > 0.0 {
        0.3 * rows[2].min(100.0) - 30.0
    } else {
        f64::NEG_INFINITY
    };
    [
        volume + on_it + position_db(rows[0]),
        on_others + position_db(rows[1]),
        on_others + network,
    ]
}

/// A recall in a version whose master was a gain on every speaker: it sets
/// the preset's, and a missing one reads as 100.
fn heard_before(preset: &Preset, volume: f64) -> [f64; 3] {
    let gain = position_db(preset.master.unwrap_or(100.0));
    heard(preset, volume, gain, gain)
}

/// The settings a start reads and leaves.
#[derive(Clone)]
struct File {
    /// AudioSync's own master, since the update where the others are heard.
    in_app: f64,
    row: f64,
    /// `in_app` as this version left it, and what it kept.
    kept: Option<(f64, SavedMaster)>,
    preset: Preset,
}

impl File {
    /// A start with the default output found at `found`, as a host does it.
    fn start(&mut self, found: Level) -> Master {
        let zones = Zones::default();
        if let Some((left, kept)) = self.kept
            && let Some(master) = master_after_older(left, self.in_app, kept)
        {
            self.in_app = master;
            self.kept = None;
        }
        let before = match self.kept {
            None => {
                self.preset.fold_master(self.in_app, None, &zones);
                Before::Update {
                    master: self.in_app,
                }
            }
            Some((left, kept)) => {
                if !self.preset.is_folded() {
                    let master = others_position(left, kept);
                    self.preset.fold_master(master, Some(TABLE[0]), &zones);
                }
                Before::Same(kept)
            }
        };
        let arrival = Arrival {
            before,
            found,
            muted: false,
            lowest_db: -64.5,
            folded: self.kept.is_some(),
            row: Some(self.row),
            fell_db: 0.0,
        };
        let lowered = arrival.lower().map(|lower| match lower {
            Lower::To(db) => level(db),
            Lower::Zero => ZERO,
        });
        let settled = arrival.settle(lowered).unwrap();
        if self.kept.is_none() {
            if arrival.loses_the_old_master(lowered) {
                self.preset.fold_master(0.0, None, &zones);
            }
            let row = &mut self.preset.members[0].volume;
            *row = row.map(|row| arrival.preset_row(row, lowered));
        }
        self.row = settled.row.unwrap_or(self.row);
        let now = Master {
            model: MasterModel::SystemVolume,
            level: lowered.unwrap_or(found),
            offset: settled.offset,
            muted: false,
            held: settled.held,
        };
        self.in_app = master_for_older(settled.saved, now, true);
        self.kept = Some((self.in_app, settled.saved));
        now
    }

    /// [`heard`] now, or, where the start left all silent, once the user has
    /// raised the volume to `raised`.
    fn heard(&self, mut master: Master, raised: f64) -> [f64; 3] {
        if master.level == ZERO {
            master.level = level(raised);
            master.held = false;
        }
        let others = 20.0 * master.gains().others.log10();
        heard(&self.preset, master.level.db, 0.0, others)
    }
}

fn never_louder(now: [f64; 3], saved: [f64; 3], cell: &str) {
    for ((speaker, now), saved) in TABLE.iter().zip(now).zip(saved) {
        assert!(
            now <= saved + 1e-6,
            "{cell}: {speaker} at {now}, not {saved}"
        );
    }
}

/// Within 1 dB of `saved`, but for what no row can give back.
fn never_quieter(now: [f64; 3], saved: [f64; 3], old: &File, cell: &str) {
    let master = old.preset.master.unwrap_or(100.0);
    // Saved above the last master, which a recall can't raise.
    let over = (position_db(master) - position_db(old.in_app)).max(0.0);
    let row = old.preset.members[0].volume.unwrap_or(0.0) * (master / old.in_app).min(1.0);
    // Over the output's own row, where its slider ends at 100.
    let past_the_end = (position_db(row) - position_db(LIVE_ROW)).max(0.0);
    for (index, (now, saved)) in now.into_iter().zip(saved).enumerate() {
        let owed = match index {
            0 => over + past_the_end,
            1 => over,
            // A device level that ran out of steps is silence.
            _ if now == f64::NEG_INFINITY => f64::INFINITY,
            _ => over,
        };
        assert!(
            saved == f64::NEG_INFINITY || now >= saved - owed - 1.0,
            "{cell}: {} at {now}, not {saved}",
            TABLE[index]
        );
    }
}

/// Every way of one cell through the update, with the default output found
/// at `found`.
fn walk(cell: &str, old: &File, found: Level) {
    const VOLUME: f64 = -10.0;
    let saved = heard_before(&old.preset, VOLUME);

    let mut updated = old.clone();
    let left = updated.start(found);
    let now = updated.heard(left, VOLUME);
    never_louder(now, saved, &format!("{cell}, updated"));
    if left.level != ZERO {
        never_quieter(now, saved, old, cell);
    }

    let mut crashed = old.clone();
    let again = crashed.start(left.level);
    let now = crashed.heard(again, VOLUME);
    never_louder(now, saved, &format!("{cell}, quit before the save"));

    let volume = if left.level == ZERO {
        VOLUME
    } else {
        left.level.db
    };
    let there = heard_before(&updated.preset, volume);
    never_louder(there, saved, &format!("{cell}, in the older version"));

    let mut untouched = updated.clone();
    let master = untouched.start(left.level);
    let now = untouched.heard(master, VOLUME);
    never_louder(now, saved, &format!("{cell}, back with nothing changed"));
    if left.level != ZERO {
        never_quieter(now, saved, old, cell);
    }

    // What a recall there leaves, or the user.
    let recalled = updated.preset.master.unwrap_or(100.0);
    for in_app in [recalled, 30.0, 10.0] {
        let mut back = File {
            in_app,
            ..updated.clone()
        };
        let master = back.start(left.level);
        let others = |master: Master| 20.0 * master.gains().others.log10();
        assert!(
            left.level == ZERO || others(master) <= position_db(in_app).min(others(left)) + 1e-6,
            "{cell}: the others play louder than left at {in_app}"
        );
        let now = back.heard(master, VOLUME);
        never_louder(now, saved, &format!("{cell}, back from {in_app}"));

        // The same preset, saved there at the volume of then.
        let mut back = File {
            in_app,
            preset: old.preset.clone(),
            ..updated.clone()
        };
        let saved = heard_before(&back.preset, volume);
        let master = back.start(left.level);
        let now = back.heard(master, VOLUME);
        never_louder(now, saved, &format!("{cell}, saved again at {in_app}"));
    }
}

// covers: S516
#[test]
fn an_older_version_never_plays_louder_than_this_one_left_it() {
    for in_app in [10.0, 30.0, 100.0] {
        let mut file = File {
            in_app,
            row: LIVE_ROW,
            kept: None,
            preset: table_preset(None, 40.0),
        };
        let left = file.start(level(-10.0));
        let (_, kept) = file.kept.unwrap();
        // The computer's volume moved since, up, down or to nothing.
        for volume in [-1.0, -10.0, -30.0, -60.0] {
            let now = Master {
                level: level(volume),
                ..left
            };
            let master = master_for_older(kept, now, true);
            let preset = table_preset(None, 40.0).with_master_for_older(master);
            let here = heard(&preset, volume, 0.0, 20.0 * now.gains().others.log10());
            let there = heard_before(&preset, volume);
            let cell = format!("master {in_app}, volume {volume}");
            never_louder(there, here, &cell);
            assert!(there[1] > here[1] - 0.1, "{cell}: as loud on the others");
        }
        let silent = Master {
            level: ZERO,
            ..left
        };
        assert_eq!(master_for_older(kept, silent, true), 0.0);
    }
}

// covers: S516
#[test]
fn a_volume_moved_at_rest_counts_for_a_preset_an_older_version_saves() {
    for rest in [-50.0, -41.0, -30.0] {
        for saved_at in [20.0, 55.0, 90.0] {
            let mut file = File {
                in_app: 50.0,
                row: LIVE_ROW,
                kept: None,
                preset: table_preset(None, 40.0),
            };
            let left = file.start(level(-10.0));
            // `kept` still has the gain of the last session.
            let (_, kept) = file.kept.unwrap();
            let moved = Master {
                level: level(rest),
                ..left
            };
            let others = master_for_older(kept, moved, true);
            file.in_app = others;
            file.kept = Some((others, kept));
            file.preset = table_preset(Some(saved_at), 40.0);
            let saved = heard_before(&file.preset, rest);
            let master = file.start(level(rest));
            let now = file.heard(master, rest);
            let cell = format!("saved at {saved_at}, the others at {others}");
            never_louder(now, saved, &cell);
            assert!(saved_at > others || now[1] > saved[1] - 1.0, "{cell}");
        }
    }
}

// covers: S502, S516
#[test]
fn no_way_through_the_update_makes_a_preset_louder_than_saved() {
    for in_app in [0.0, 10.0, 30.0, 100.0] {
        for saved_at in [None, Some(0.0), Some(10.0), Some(30.0), Some(100.0)] {
            for row in [0.0, 30.0, 100.0] {
                let old = File {
                    in_app,
                    row: LIVE_ROW,
                    kept: None,
                    preset: table_preset(saved_at, row),
                };
                let cell = format!("master {in_app}, preset {saved_at:?}, row {row}");
                walk(&cell, &old, level(-10.0));
                walk(&format!("{cell}, found at 0"), &old, ZERO);
            }
        }
    }
}
