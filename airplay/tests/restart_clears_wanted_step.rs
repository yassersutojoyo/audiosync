//! A step wanted before any speaker sounds, through a quiet run, outlives
//! a timeline restart; the first cut of the new timeline then names packet
//! `next_cut - 6` with `next_cut` at 1.

mod common;

use std::time::Duration;

use audiosync_airplay::sdp::Codec;
use audiosync_airplay::stream::StreamConfig;
use common::rig::{Rig, speaker};

#[test]
fn a_restart_during_a_quiet_run_with_a_step_wanted_cuts_on() {
    let mut rig = Rig::new(StreamConfig {
        latency_frames: 4_410,
        ..StreamConfig::default()
    });
    let mut late = speaker(1, Codec::Pcm);
    late.delay = Duration::from_secs(2);
    rig.add(late);
    // No host frames: every packet cut is silent, so the quiet run grows.
    rig.run_for(Duration::from_millis(500));
    // A gap before the speaker sounds: the step is wanted but can't start.
    rig.stream.step_up(rig.now);
    rig.run_for(Duration::from_millis(100));
    rig.stream.restart(rig.now);
    rig.answer_flushes();
    rig.run_for(Duration::from_millis(100));
    assert!(rig.stream.next_packet() > 0, "the new timeline cuts");
}
