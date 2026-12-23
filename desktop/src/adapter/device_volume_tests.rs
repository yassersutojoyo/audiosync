//! The device-volume hint and its fix through the adapter, the way the
//! windows drive them (spec S192 to S202): what a speaker row shows, and the
//! only writes, which a click makes.

use std::time::{Duration, Instant};

use audiosync_core::policy::device_volume::{DeviceVolume, Hint};
use audiosync_core::volume::DEFAULT_LOCAL_POSITION;

use super::AudioAdapter;
use crate::DeviceVolumeHint;
use crate::audio::backend::{AudioBackend, OutputKind};
use crate::audio::mock::{MockBackend, VolumeWrite};
use crate::data_folder::held::hold;
use crate::debug_log::{DebugLog, FILE_NAME, TEST_FLUSH, read_messages, test_dir};
use crate::settings::{self, SettingsFile};
use crate::ui_model::{AllPhase, AllProgress, Backend, SheetState};
use crate::view::{calibrate_all_volume, speaker_item};

const SPEAKERS: &str = "speakers";
const HEADPHONES: &str = "headphones";
const PLAYER_PID: u32 = 2000;

/// The mock world: two outputs, both off, and one app.
fn audio() -> MockBackend {
    let mut audio = MockBackend::empty();
    audio.connect_output(SPEAKERS, "Speakers");
    audio.connect_output(HEADPHONES, "Headphones");
    audio.add_app(PLAYER_PID, "player.exe");
    audio
}

fn adapter(audio: MockBackend) -> AudioAdapter<MockBackend> {
    AudioAdapter::new(audio, || "09.41".to_owned(), DebugLog::default())
}

/// The UI's ID of output `endpoint_id`.
fn key(endpoint_id: &str) -> String {
    format!("lc:{endpoint_id}")
}

fn hint(adapter: &AudioAdapter<MockBackend>, endpoint_id: &str) -> Option<Hint> {
    adapter
        .snapshot()
        .speaker(&key(endpoint_id))
        .expect("listed")
        .device_volume
}

/// What the main window's row of output `endpoint_id` shows of it.
fn row(adapter: &AudioAdapter<MockBackend>, endpoint_id: &str) -> (DeviceVolumeHint, i32) {
    let state = adapter.snapshot();
    let speaker = state.speaker(&key(endpoint_id)).expect("listed");
    let item = speaker_item(&state, speaker, false, false, None);
    (item.device_volume, item.device_volume_percent)
}

fn level(volume: f32) -> VolumeWrite {
    VolumeWrite::Level {
        id: SPEAKERS.to_owned(),
        level: volume,
    }
}

fn unmute() -> VolumeWrite {
    VolumeWrite::Unmute {
        id: SPEAKERS.to_owned(),
    }
}

// covers: S196, S198
#[test]
fn a_switched_on_output_at_13_percent_shows_the_low_hint() {
    let mut audio = audio();
    audio.set_output_level(SPEAKERS, 0.13);
    audio.set_output_level(HEADPHONES, 0.13);
    let mut adapter = adapter(audio);
    assert_eq!(hint(&adapter, SPEAKERS), None, "off: nothing is read");
    assert_eq!(row(&adapter, SPEAKERS).0, DeviceVolumeHint::None);

    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    assert_eq!(hint(&adapter, SPEAKERS), Some(Hint::Low { percent: 13 }));
    assert_eq!(row(&adapter, SPEAKERS), (DeviceVolumeHint::Low, 13));
    assert_eq!(hint(&adapter, HEADPHONES), None, "only outputs that are on");
    assert_eq!(row(&adapter, HEADPHONES).0, DeviceVolumeHint::None);

    // It shows whether or not streaming runs, and AudioSync's own slider
    // stays where it was.
    adapter.set_running(false);
    assert!(!adapter.snapshot().running);
    assert_eq!(hint(&adapter, SPEAKERS), Some(Hint::Low { percent: 13 }));
    let speakers = adapter.snapshot().speaker(&key(SPEAKERS)).cloned().unwrap();
    assert_eq!(speakers.volume, DEFAULT_LOCAL_POSITION);

    // Raised to 26 % in Windows, the hint goes at the next poll.
    adapter.audio_mut().set_output_level(SPEAKERS, 0.26);
    assert!(adapter.poll(), "the row changed");
    assert_eq!(hint(&adapter, SPEAKERS), None);
    assert_eq!(row(&adapter, SPEAKERS).0, DeviceVolumeHint::None);
    // And switched off, the row shows nothing again.
    adapter.audio_mut().set_output_level(SPEAKERS, 0.13);
    adapter.poll();
    adapter.set_speaker_enabled(&key(SPEAKERS), false);
    assert_eq!(hint(&adapter, SPEAKERS), None);
}

// covers: S196, S198
#[test]
fn a_muted_output_shows_the_unmute_fix() {
    let mut audio = audio();
    audio.mute_output(SPEAKERS, true);
    let mut adapter = adapter(audio);
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    assert_eq!(hint(&adapter, SPEAKERS), Some(Hint::Muted));
    assert_eq!(row(&adapter, SPEAKERS).0, DeviceVolumeHint::Muted);

    adapter.audio_mut().set_output_level(SPEAKERS, 0.13);
    assert!(adapter.poll());
    assert_eq!(
        hint(&adapter, SPEAKERS),
        Some(Hint::MutedAndLow { percent: 13 })
    );
    assert_eq!(row(&adapter, SPEAKERS), (DeviceVolumeHint::MutedLow, 13));

    // Unmuted in Windows, it is only low.
    adapter.audio_mut().mute_output(SPEAKERS, false);
    assert!(adapter.poll());
    assert_eq!(row(&adapter, SPEAKERS), (DeviceVolumeHint::Low, 13));
}

// covers: S197
#[test]
fn the_fix_sets_75_percent_and_unmutes_once_each() {
    let mut audio = audio();
    audio.mute_output(SPEAKERS, true);
    audio.set_output_level(SPEAKERS, 0.13);
    let record = audio.volume_record();
    let mut adapter = adapter(audio);
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    // Windows' notification comes some time after the writes.
    adapter.audio_mut().hold_volume_notifications(true);
    adapter.fix_device_volume(&key(SPEAKERS));
    assert_eq!(record.writes(), [level(0.75), unmute()]);
    // The row follows that notification, not the values written.
    assert_eq!(row(&adapter, SPEAKERS), (DeviceVolumeHint::MutedLow, 13));
    assert!(!adapter.poll(), "nothing reported yet");
    adapter.audio_mut().hold_volume_notifications(false);
    assert!(adapter.poll(), "the notification came");
    assert_eq!(hint(&adapter, SPEAKERS), None);
    // Nothing is left to fix, so a second click writes nothing.
    adapter.fix_device_volume(&key(SPEAKERS));
    assert_eq!(record.writes().len(), 2);

    // Muted at 90 %: only unmuted, and left at 90 %.
    adapter.audio_mut().set_output_level(SPEAKERS, 0.9);
    adapter.audio_mut().mute_output(SPEAKERS, true);
    adapter.poll();
    assert_eq!(row(&adapter, SPEAKERS).0, DeviceVolumeHint::Muted);
    adapter.fix_device_volume(&key(SPEAKERS));
    assert_eq!(record.writes()[2..], [unmute()]);
    adapter.poll();
    let speakers = adapter
        .audio_mut()
        .outputs()
        .into_iter()
        .find(|output| output.id == SPEAKERS)
        .unwrap();
    assert_eq!(
        speakers.device_volume,
        Some(DeviceVolume {
            volume: Some(f64::from(0.9_f32)),
            muted: Some(false)
        })
    );
    assert_eq!(speakers.volume, DEFAULT_LOCAL_POSITION, "AudioSync's own");

    // A write the device ignores leaves the hint and the fix as they were,
    // and the next click tries again.
    adapter.audio_mut().set_output_level(SPEAKERS, 0.1);
    adapter.poll();
    adapter.audio_mut().ignore_volume_writes(true);
    adapter.fix_device_volume(&key(SPEAKERS));
    adapter.poll();
    assert_eq!(row(&adapter, SPEAKERS), (DeviceVolumeHint::Low, 10));
    adapter.fix_device_volume(&key(SPEAKERS));
    assert_eq!(record.writes()[3..], [level(0.75), level(0.75)]);

    // An output that is off and an AirPlay speaker have nothing to fix.
    adapter.fix_device_volume(&key(HEADPHONES));
    adapter.fix_device_volume("ap:02005E005301");
    adapter.fix_device_volume("nonsense");
    assert_eq!(record.writes().len(), 5);
}

// covers: S192, S197
#[test]
fn nothing_is_written_without_a_click() {
    let dir = test_dir("adapter-device-volume-writes");
    let path = dir.join(settings::FILE_NAME);
    let launch = |audio: MockBackend| {
        let file = SettingsFile::at(path.clone());
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file)
    };
    // A first run switches both outputs on, then quits.
    let mut adapter = launch(audio());
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    adapter.set_speaker_enabled(&key(HEADPHONES), true);
    adapter.save_settings();
    drop(adapter);

    // The next launch finds the speakers muted at 13 % and the headphones
    // at 5 %: shown, never written.
    let mut audio = audio();
    audio.mute_output(SPEAKERS, true);
    audio.set_output_level(SPEAKERS, 0.13);
    audio.set_output_level(HEADPHONES, 0.05);
    let record = audio.volume_record();
    let mut adapter = launch(audio);
    assert_eq!(
        hint(&adapter, SPEAKERS),
        Some(Hint::MutedAndLow { percent: 13 })
    );
    assert_eq!(hint(&adapter, HEADPHONES), Some(Hint::Low { percent: 5 }));
    // A start, a source change while streaming, a stop and a start again.
    adapter.set_running(true);
    assert!(adapter.snapshot().running);
    adapter.select_source(&format!("app:{PLAYER_PID}:player.exe"));
    adapter.set_running(false);
    adapter.set_running(true);
    // Unplugged and plugged in again, switched off and on again.
    adapter.audio_mut().disconnect_output(HEADPHONES);
    adapter.poll();
    adapter.audio_mut().connect_output(HEADPHONES, "Headphones");
    adapter.poll();
    adapter.set_speaker_enabled(&key(SPEAKERS), false);
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    adapter.poll();
    assert_eq!(hint(&adapter, HEADPHONES), Some(Hint::Low { percent: 5 }));
    // AudioSync quits.
    adapter.save_settings();
    drop(adapter);
    assert_eq!(record.writes(), []);
    assert!(
        record.watched().is_empty(),
        "quitting removes every listener"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The level output [`SPEAKERS`] goes back to after a crash, in percent, as
/// the settings file has it now.
fn found_on_disk(path: &std::path::Path) -> Option<f64> {
    let (saved, _) = SettingsFile::at(path.to_path_buf()).load();
    let found = saved.local_volumes.found.get(SPEAKERS)?;
    Some((found * 100.0).round())
}

/// The adapter over a settings file at `path`, with [`SPEAKERS`] found at
/// 18 % and turned up to 80 % while it plays.
fn turned_up(path: &std::path::Path) -> AudioAdapter<MockBackend> {
    let mut audio = audio();
    audio.set_output_level(SPEAKERS, 0.18);
    let file = SettingsFile::at(path.to_path_buf());
    let mut adapter =
        AudioAdapter::with_settings(audio, || "09.41".to_owned(), DebugLog::default(), file);
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    adapter.set_running(true);
    // Saved before the next poll, so a crash now still puts it back.
    assert_eq!(found_on_disk(path), Some(18.0), "found level saved");
    adapter.audio_mut().set_output_level(SPEAKERS, 0.8);
    adapter.poll();
    adapter.wait_for_saves_as_the_app();
    adapter
}

/// The second start sets the remembered 80 %, while the disk is busy with
/// the save of another speaker's volume.
// covers: S472
#[test]
fn a_found_level_is_saved_as_the_output_starts_playing() {
    let path = test_dir("adapter-local-volume-saved").join(settings::FILE_NAME);
    let mut adapter = turned_up(&path);
    adapter.set_running(false);
    let until = Instant::now() + Duration::from_secs(60);
    while found_on_disk(&path).is_some() && Instant::now() < until {
        adapter.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(found_on_disk(&path), None, "back at 18 %, and saved so");

    let disk = hold(&path);
    adapter.set_speaker_volume(&key(HEADPHONES), 20.0);
    adapter.poll();
    assert!(disk.is_busy(), "the poll didn't wait for the disk");
    let (seen, writes) = std::sync::mpsc::channel();
    let file = path.clone();
    adapter.audio_mut().look_at_volume_writes(move |write| {
        let _ = seen.send((write.clone(), found_on_disk(&file)));
    });
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        disk.let_go();
    });
    adapter.set_running(true);
    assert_eq!(
        writes.try_iter().collect::<Vec<_>>(),
        [(level(0.8), Some(18.0))],
        "the file has the level to go back to before the output gets louder"
    );
}

/// A row at 80 is being saved as the user sets 20 and quits.
// covers: S351, S385, S472
#[test]
fn a_quit_puts_the_levels_back_before_it_waits_for_the_disk_and_saves_the_last_state() {
    let path = test_dir("adapter-quit-on-a-slow-disk").join(settings::FILE_NAME);
    let mut adapter = turned_up(&path);
    let disk = hold(&path);
    adapter.set_speaker_volume(&key(SPEAKERS), 80.0);
    adapter.poll();
    adapter.set_speaker_volume(&key(SPEAKERS), 20.0);
    let (seen, writes) = std::sync::mpsc::channel();
    adapter.audio_mut().look_at_volume_writes(move |write| {
        let _ = seen.send((write.clone(), disk.is_busy()));
        disk.let_go();
    });
    adapter.save_settings();
    adapter.shut_down();
    assert_eq!(
        writes.try_iter().next(),
        Some((level(0.18), true)),
        "the level goes back while the disk is still busy"
    );
    let (saved, _) = SettingsFile::at(path).load();
    assert_eq!(saved.outputs[SPEAKERS].volume, 20.0, "the last one set");
    assert!(saved.local_volumes.found.is_empty(), "nothing is owed");
}

// covers: S472
#[test]
fn a_remembered_level_whose_save_fails_reports_the_notice_from_that_poll() {
    let dir = test_dir("adapter-local-volume-save-fails");
    let path = dir.join(settings::FILE_NAME);
    let file = SettingsFile::at(path.clone());
    let mut adapter =
        AudioAdapter::with_settings(audio(), || "09.41".to_owned(), DebugLog::default(), file);
    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    adapter.set_running(true);
    adapter.poll();
    let blocked = crate::data_folder::temporary_path(&path);
    std::fs::create_dir(&blocked).expect("blocked");
    // Lowered in Windows while it plays, with no hint: only the memory changes.
    adapter.audio_mut().set_output_level(SPEAKERS, 0.5);
    assert!(adapter.poll(), "the notice shows from this poll");
    let shown: Vec<_> = adapter
        .snapshot()
        .notices
        .into_iter()
        .map(|notice| notice.message)
        .collect();
    assert_eq!(shown, [crate::ui_model::NoticeMessage::SettingsNotSaved]);
    drop(adapter);
    let _ = std::fs::remove_dir_all(dir);
}

// covers: S197
#[test]
fn calibrate_all_shows_a_quiet_or_muted_reference_before_a_run_with_its_fix() {
    let mut audio = MockBackend::empty();
    audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    audio.connect_output(HEADPHONES, "Headphones");
    audio.mute_output(SPEAKERS, true);
    audio.set_output_level(HEADPHONES, 0.13);
    let record = audio.volume_record();
    let mut adapter = adapter(audio);
    let before = |adapter: &AudioAdapter<MockBackend>| {
        let (hint, percent, id) = calibrate_all_volume(&adapter.snapshot());
        (hint, percent, id.to_string())
    };
    assert_eq!(
        before(&adapter).0,
        DeviceVolumeHint::None,
        "the reference is off"
    );

    adapter.set_speaker_enabled(&key(SPEAKERS), true);
    adapter.set_speaker_enabled(&key(HEADPHONES), true);
    let (hint, _, id) = before(&adapter);
    assert_eq!(hint, DeviceVolumeHint::Muted, "only the reference's");
    assert_eq!(id, key(SPEAKERS));

    // The button is the row's fix: unmuted, and left at its volume.
    adapter.fix_device_volume(&id);
    assert_eq!(record.writes(), [unmute()]);
    adapter.poll();
    assert_eq!(
        before(&adapter).0,
        DeviceVolumeHint::None,
        "a normal volume hides it"
    );

    adapter.audio_mut().set_output_level(SPEAKERS, 0.13);
    adapter.poll();
    assert_eq!(before(&adapter), (DeviceVolumeHint::Low, 13, key(SPEAKERS)));
    adapter.fix_device_volume(&id);
    assert_eq!(record.writes()[1..], [level(0.75)]);
    adapter.audio_mut().set_output_level(SPEAKERS, 0.13);
    adapter.poll();

    // During a run and with its results, the section is gone.
    let mut state = adapter.snapshot();
    state.calibrate_all.phase = AllPhase::Running(AllProgress::Preparing);
    assert_eq!(calibrate_all_volume(&state).0, DeviceVolumeHint::None);
    let mut state = adapter.snapshot();
    state.calibrate_all.sheet = Some(SheetState {
        rows: Vec::new(),
        airplay: None,
        ended: None,
        failure: None,
        again_ended: None,
        can_apply: false,
        applied: false,
        can_undo: false,
        undone: false,
    });
    assert_eq!(calibrate_all_volume(&state).0, DeviceVolumeHint::None);
    assert_eq!(before(&adapter).0, DeviceVolumeHint::Low);
}

// covers: S197
#[test]
fn calibrate_all_logs_the_reference_volume_and_mute_at_its_start() {
    let dir = test_dir("calibrate-all-reference-volume");
    let log = DebugLog::new(Some(dir.join(FILE_NAME)));
    let mut audio = MockBackend::empty();
    audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    audio.set_output_level(SPEAKERS, 0.13);
    let mut adapter = AudioAdapter::new(audio, || "09.41".to_owned(), log.clone());
    adapter.set_speaker_enabled(&key(SPEAKERS), true);

    adapter.start_calibrate_all();
    assert!(log.flush(TEST_FLUSH));
    let messages = read_messages(&dir.join(FILE_NAME));
    assert!(
        messages
            .iter()
            .any(|line| line == "Calibrate All reference volume: 13%, not muted, low"),
        "{messages:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// The This PC row shows "System 13%" while it is off too, as the Mac's
/// built-in speakers do, with no low-volume hint: its level is read only.
/// Nothing is written at launch, at a start or stop, or as its panel
/// opens; only another output that is off stays unread.
// covers: S192, S197
#[test]
fn the_reference_shows_its_system_volume_while_off_and_writes_nothing() {
    let mut audio = audio();
    audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    audio.set_output_level(SPEAKERS, 0.13);
    audio.set_output_level(HEADPHONES, 0.13);
    let record = audio.volume_record();
    let mut adapter = adapter(audio);
    adapter.set_running(true);
    adapter.poll();
    adapter.set_running(false);
    adapter.poll();

    let state = adapter.snapshot();
    let speaker = state.speaker(&key(SPEAKERS)).expect("listed");
    assert!(!speaker.enabled);
    let item = speaker_item(&state, speaker, false, true, None);
    assert_eq!(item.system_volume, 13, "System 13% while off");
    assert!(item.system_open, "its panel opens");
    assert_eq!(
        item.device_volume,
        DeviceVolumeHint::None,
        "no hint while off"
    );
    assert_eq!(
        hint(&adapter, HEADPHONES),
        None,
        "another output off: unread"
    );
    assert!(record.writes().is_empty(), "{:?}", record.writes());
}

/// Headphones and in-ears get no low-volume hint: 18 % is already loud in
/// the ears. Speakers keep it.
#[test]
fn headphones_show_no_device_volume_hint_and_speakers_still_do() {
    let in_ears = || crate::audio::outputs::DeviceTraits {
        form_factor: Some(crate::audio::outputs::form_factor::HEADPHONES),
        enumerator: Some("USB".to_owned()),
        ..Default::default()
    };
    let mut audio = MockBackend::empty();
    audio.connect_output_as(SPEAKERS, "Speakers", OutputKind::BuiltIn);
    audio.connect_output(HEADPHONES, "IEM");
    audio.connect_output("edifier", "Edifier");
    audio.set_output_traits(SPEAKERS, in_ears());
    audio.set_output_traits(HEADPHONES, in_ears());
    for id in [SPEAKERS, HEADPHONES, "edifier"] {
        audio.set_output_level(id, 0.18);
    }
    let mut adapter = adapter(audio);
    for id in [SPEAKERS, HEADPHONES, "edifier"] {
        adapter.set_speaker_enabled(&key(id), true);
    }
    assert_eq!(row(&adapter, HEADPHONES).0, DeviceVolumeHint::None);
    assert_eq!(row(&adapter, "edifier"), (DeviceVolumeHint::Low, 18));
    assert_eq!(
        calibrate_all_volume(&adapter.snapshot()).0,
        DeviceVolumeHint::None,
        "a reference in the ears"
    );
}

/// Headphones took the default over from the playing speakers, and the master went down on them.
// covers: S196, S524
#[test]
fn a_speaker_that_goes_down_with_the_master_is_judged_by_its_own_volume() {
    for (own, expected) in [(50.0, None), (20.0, Some(Hint::Low { percent: 20 }))] {
        let mut audio = audio();
        audio.read_decibels(false);
        audio.set_default_output(SPEAKERS);
        audio.set_output_level(HEADPHONES, 0.9);
        let mut adapter = adapter(audio);
        adapter.set_speaker_enabled(&key(SPEAKERS), true);
        adapter.set_running(true);
        adapter.set_master_volume(own);
        adapter.poll();
        adapter.audio_mut().set_default_output(HEADPHONES);
        adapter.poll();
        adapter.set_master_volume(10.0);
        adapter.poll();
        let state = adapter.snapshot();
        let read = state
            .speaker(&key(SPEAKERS))
            .and_then(|row| row.system_volume);
        let read = read.and_then(|now| now.volume).expect("it reads") * 100.0;
        assert!(
            read < own - 5.0,
            "it went down from {own} %, not to {read} %"
        );
        assert_eq!(hint(&adapter, SPEAKERS), expected, "at {own} %");
    }
}
