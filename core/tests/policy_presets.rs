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
    assert_eq!(folded(50.0, 0.0), same, "nothing to be below");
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
        self.arrives(before, found, Some(self.row), false)
    }

    /// The table's default output arrives, with its own row at `row`, and
    /// takes a lower volume unless it `refuses`.
    fn arrives(&mut self, before: Before, found: Level, row: Option<f64>, refuses: bool) -> Master {
        let arrival = Arrival {
            before,
            found,
            muted: false,
            lowest_db: -64.5,
            folded: matches!(before, Before::Same(_)),
            row,
            fell_db: 0.0,
        };
        let lower = arrival.lower().filter(|_| !refuses);
        let lowered = lower.map(|lower| match lower {
            Lower::To(db) => level(db),
            Lower::Zero => ZERO,
        });
        let settled = arrival.settle(lowered).unwrap();
        if arrival.loses_the_old_master(lowered) {
            self.preset.fold_master(100.0, None, &Zones::default());
        }
        if !arrival.folded {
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
    /// raised the volume to where the old master `in_app` had the others.
    fn heard(&self, mut master: Master, in_app: f64) -> [f64; 3] {
        if master.level == ZERO {
            master.level = level(position_db(in_app));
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
    let mut updated = old.clone();
    let left = updated.start(found);
    // Left silent, the computer could be raised to 0 dB before the update too.
    let volume = if left.level == ZERO { 0.0 } else { -10.0 };
    let saved = heard_before(&old.preset, volume);
    let now = updated.heard(left, old.in_app);
    never_louder(now, saved, &format!("{cell}, updated"));
    if left.level != ZERO {
        never_quieter(now, saved, old, cell);
    }

    let mut crashed = old.clone();
    let again = crashed.start(left.level);
    let now = crashed.heard(again, old.in_app);
    never_louder(now, saved, &format!("{cell}, quit before the save"));

    let volume = if left.level == ZERO {
        volume
    } else {
        left.level.db
    };
    let there = heard_before(&updated.preset, volume);
    never_louder(there, saved, &format!("{cell}, in the older version"));

    let mut untouched = updated.clone();
    let master = untouched.start(left.level);
    let now = untouched.heard(master, old.in_app);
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
        let now = back.heard(master, in_app);
        never_louder(now, saved, &format!("{cell}, back from {in_app}"));

        // The same preset, saved there at the volume of then.
        let mut back = File {
            in_app,
            preset: old.preset.clone(),
            ..updated.clone()
        };
        let saved = heard_before(&back.preset, volume);
        let master = back.start(left.level);
        let now = back.heard(master, in_app);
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
            let now = file.heard(master, others);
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

// covers: S502, S516
#[test]
fn an_update_leaves_every_speaker_of_a_preset_its_level_but_for_the_difference() {
    // The old master, the preset's, and its rows on another output and on a
    // network speaker, before the update and after.
    let cells = [
        ("at the old master", 40.0, 40.0, [60.0, 60.0], [60.0, 60.0]),
        ("above it", 40.0, 100.0, [60.0, 60.0], [60.0, 60.0]),
        ("an old master of 0", 0.0, 40.0, [60.0, 60.0], [60.0, 60.0]),
        ("one of 0 as well", 0.0, 0.0, [60.0, 60.0], [0.0, 0.0]),
        ("saved at 0", 40.0, 0.0, [60.0, 60.0], [0.0, 0.0]),
        // 200 log10(50 / 40) steps.
        ("below it", 50.0, 40.0, [60.0, 60.0], [48.0, 40.618]),
        // 95.4 steps, more than the row has.
        ("far below it", 60.0, 20.0, [60.0, 90.0], [20.0, 0.0]),
    ];
    for (cell, in_app, saved_at, [other, network], wanted) in cells {
        let mut preset = table_preset(Some(saved_at), other);
        preset.members[2].volume = Some(network);
        let old = File {
            in_app,
            row: LIVE_ROW,
            kept: None,
            preset,
        };
        for found in [ZERO, level(-10.0)] {
            let cell = format!("{cell}, found at {}", found.position);
            let mut updated = old.clone();
            let left = updated.start(found);
            if left.level == ZERO {
                assert_eq!(left.gains().others, 0.0, "{cell}: the first sound");
            }
            let mut crashed = old.clone();
            crashed.start(left.level);
            let mut back = updated.clone();
            back.start(left.level);
            // A recall in the older version sets the preset's master there.
            let mut recalled = updated.clone();
            recalled.in_app = saved_at;
            recalled.start(left.level);
            for (way, file) in [
                ("updated", updated),
                ("quit before the save", crashed),
                ("back from an older version", back),
                ("recalled in an older version", recalled),
            ] {
                let rows = file.preset.members[1..].iter().map(|m| m.volume.unwrap());
                let rows: Vec<f64> = rows.collect();
                let near = rows.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 0.01);
                assert!(near, "{cell}, {way}: {rows:?}, not {wanted:?}");
            }
            walk(&cell, &old, found);
        }
    }
}

// covers: S502, S516
#[test]
fn a_computer_above_0_after_an_old_master_of_0_plays_no_preset_louder() {
    let update = Before::Update { master: 0.0 };
    let file = |saved_at, row| File {
        in_app: 0.0,
        row: LIVE_ROW,
        kept: None,
        preset: table_preset(Some(saved_at), row),
    };
    // The default output of the update, which it lowered to 0.
    let mut elsewhere = file(50.0, LIVE_ROW);
    elsewhere.arrives(update, level(-10.0), Some(LIVE_ROW), false);
    let moved = Before::Changed(elsewhere.kept.unwrap().1);
    let ways = [
        ("no row to fold", update, None, false),
        ("the write refused", update, Some(LIVE_ROW), true),
        ("the default moved here", moved, Some(LIVE_ROW), false),
        ("moved here the first time", moved, None, false),
        ("moved here, the write refused", moved, Some(LIVE_ROW), true),
    ];
    for (way, before, live, refuses) in ways {
        for (saved_at, row) in [0.0, 10.0, 50.0, 100.0]
            .into_iter()
            .flat_map(|saved_at| [30.0, LIVE_ROW, 100.0].map(|row| (saved_at, row)))
        {
            for found in [0.0, -10.0] {
                let mut file = file(saved_at, row);
                let saved = heard_before(&file.preset, found);
                file.preset.fold_master(0.0, None, &Zones::default());
                let left = file.arrives(before, level(found), live, refuses);
                // The others wait for the user's next move, here down.
                for fell in [0.0, 0.5, 20.0] {
                    let now = Master {
                        level: level(left.level.db - fell),
                        held: fell == 0.0,
                        ..left
                    };
                    let others = 20.0 * now.gains().others.log10();
                    let now = heard(&file.preset, now.level.db, 0.0, others);
                    let cell = format!(
                        "{way}, saved at {saved_at}, row {row}, found at {found} dB, down by {fell}"
                    );
                    never_louder(now, saved, &cell);
                    let same = saved[0] == f64::NEG_INFINITY || now[0] > saved[0] - 1.0;
                    assert!(fell > 0.0 || row > LIVE_ROW || same, "{cell}: {}", now[0]);
                }
            }
        }
    }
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

// covers: S518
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

            // Before S518 only an own volume above 100 told that a speaker had left.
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

// covers: S518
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

// covers: S518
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

/// The zones a preset stores, without the mark of its master (S516).
fn zone_ids(preset: &Preset) -> Vec<&str> {
    let ids = preset.zones.iter().map(|zone| zone.id.as_str());
    ids.filter(|&id| id != FOLDED_ZONE).collect()
}

// covers: S518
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

// covers: S251, S518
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

// covers: S251, S518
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

// covers: S251, S518
#[test]
fn an_own_volume_above_100_is_read_at_the_lowest_zone_that_played() {
    // The porch is in no zone either, so nothing says which of the two was in z2.
    let taken_out = |own: f64, z2: f64| {
        let mut house = House::saved("ap:kitchen", own, 10.0, z2);
        house.zones.remove_speaker("ap:kitchen");
        house.zones.delete("z2");
        house.preset.read_left_zones(&house.zones);
        house.recalled()
    };
    assert_eq!(taken_out(150.0, 50.0), 15.0, "as it was heard, not 75");
    assert_eq!(taken_out(500.0, 0.0), 50.0, "as it was heard, not silent");

    let mut house = House::saved("ap:kitchen", 500.0, 0.0, 10.0);
    house.zones.delete("z1");
    house.preset.read_left_zones(&house.zones);
    assert_eq!(house.recalled(), 0.0, "only it was in z1, which was at 0");
}

// covers: S251, S518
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

// covers: S516, S518
#[test]
fn reading_the_left_zones_keeps_the_marks_of_a_fold() {
    let mut folded = old_preset(25.0);
    folded.fold_master(50.0, None, &zones());
    let mut on_system_volume = old_preset(25.0);
    on_system_volume.master = None;
    for preset in [folded, on_system_volume.with_master_for_older(15.0)] {
        assert!(preset.is_folded());
        let mut read = preset.clone();
        read.read_left_zones(&zones());
        assert_eq!(
            read.members[2], preset.members[2],
            "no zone of it was deleted"
        );
        assert_eq!(read.zones, preset.zones);
        read.read_left_zones(&Zones::default());
        assert_eq!(read.held_at(), preset.held_at());
        assert!(read.is_folded());
    }
}
