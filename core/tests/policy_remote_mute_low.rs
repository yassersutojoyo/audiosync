//! S277: a second MuteToggle brings back the level the first one muted. A
//! speaker at device level 0.5 (audible, just above -30 dB) shows row 0, so
//! the first toggle mutes it and remembers 0; the second must unmute it.

use audiosync_core::policy::remote::{Action, Command, Event, OwnVolume, Remote};

fn toggle(remote: &mut Remote, level: f64, at: f64) -> Action {
    remote
        .decide(&Event {
            speaker: "Kitchen",
            row: Some("kitchen"),
            member: false,
            command: Command::MuteToggle,
            app: None,
            volume: OwnVolume {
                level,
                dragging: false,
                echo: false,
                reported: None,
            },
            at,
        })
        .action
}

// covers: S277
#[test]
fn a_second_mute_toggle_unmutes_a_speaker_below_level_one() {
    let mut remote = Remote::default();
    assert_eq!(
        toggle(&mut remote, 0.5, 0.0),
        Action::Move { from: 0.5, to: 0.0 }
    );
    match toggle(&mut remote, 0.0, 5.0) {
        Action::Move { to, .. } if to > 0.0 => {}
        other => panic!("the second toggle leaves the speaker muted: {other:?}"),
    }
}

// covers: S277
#[test]
fn a_second_mute_toggle_brings_back_the_unrounded_level() {
    let mut remote = Remote::default();
    toggle(&mut remote, 37.4, 0.0);
    assert_eq!(
        toggle(&mut remote, 0.0, 5.0),
        Action::Move {
            from: 0.0,
            to: 37.4
        }
    );
}
