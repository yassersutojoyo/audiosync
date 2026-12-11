//! A faded step (a receiver's steady resend rate, or a failed margin try:
//! `fade_step` in stream.rs) keeps "silent until packet N" in the old
//! timeline's packet numbers. A timeline restart starts the count again at 0
//! and never clears it, so every packet of the new timeline is cut silent
//! until the count passes N again: a silence on every speaker as long as the
//! stream had played before the step.

mod common;

use std::time::Duration;

use audiosync_airplay::rtp::ResendRequest;
use audiosync_airplay::sdp::Codec;
use audiosync_airplay::stream::{SpeakerId, StreamConfig, StreamEvent};
use common::rig::{Host, Rig, decode, speaker};

fn rig() -> (Rig, SpeakerId) {
    let mut rig = Rig::new(StreamConfig {
        latency_frames: 4_410,
        input_frames: 88_200,
        ..StreamConfig::default()
    });
    rig.host = Some(Host::new(0.0));
    let id = rig.add(speaker(1, Codec::Pcm));
    (rig, id)
}

fn sounds(payload: &[u8]) -> bool {
    decode(Codec::Pcm, payload)
        .iter()
        .any(|frame| *frame != [0, 0])
}

/// The packets with sound sent 5 to 10 s after `restarted`.
fn sounding_after(rig: &mut Rig, id: SpeakerId, restarted: f64) -> usize {
    // The restart's FLUSH reaches the rig's event list, then is answered.
    rig.drain();
    rig.answer_flushes();
    assert!(!rig.stream.waits_for_flush(id), "the FLUSH was answered");
    assert!(
        rig.events.iter().any(|event| matches!(
            event,
            StreamEvent::Timeline {
                restarted: true,
                ..
            }
        )),
        "the timeline restarted"
    );
    rig.run_for(Duration::from_secs(10));
    rig.audio(id)
        .iter()
        .filter(|packet| packet.at > restarted + 5.0 && sounds(&packet.payload))
        .count()
}

/// Plays 30 s, steps Lf up with a fade when `step`, then restarts.
fn after_a_forced_step(step: bool) -> usize {
    let (mut rig, id) = rig();
    rig.run_for(Duration::from_secs(30));
    if step {
        rig.stream.step_up(rig.now);
    }
    rig.run_for(Duration::from_secs(2));
    assert_eq!(
        rig.stream.latency_frames(),
        if step { 8_820 } else { 4_410 }
    );
    let last = rig.audio(id).last().cloned().expect("audio");
    assert!(sounds(&last.payload), "sound before the restart");
    rig.stream.restart(rig.now);
    let restarted = rig.t();
    sounding_after(&mut rig, id, restarted)
}

/// Plays 72 s, the receiver asking for a packet again every 2 s when
/// `lossy` (the television on a jittery network), then the sender's thread
/// stalls 3 s, as a machine waking from sleep, and the hole restarts the
/// timeline.
fn after_a_resend_rate_step(lossy: bool) -> usize {
    let (mut rig, id) = rig();
    for _ in 0..36 {
        rig.run_for(Duration::from_secs(2));
        if lossy {
            let lost = rig.audio(id).last().cloned().expect("audio");
            let request = ResendRequest {
                seq: 1,
                first: lost.header.seq,
                count: 1,
            };
            rig.stream
                .handle_control_packet(id, &request.encode(), rig.now);
            rig.drain();
        }
    }
    rig.run_for(Duration::from_secs(2));
    assert_eq!(
        rig.stream.latency_frames(),
        if lossy { 17_640 } else { 4_410 }
    );
    let last = rig.audio(id).last().cloned().expect("audio");
    assert!(sounds(&last.payload), "sound before the stall");
    rig.jump_to(rig.now + Duration::from_secs(3));
    let restarted = rig.t();
    sounding_after(&mut rig, id, restarted)
}

#[test]
fn control_the_sound_comes_back_after_a_restart() {
    assert!(after_a_forced_step(false) > 0);
}

#[test]
fn control_the_sound_comes_back_after_a_stall() {
    assert!(after_a_resend_rate_step(false) > 0);
}

#[test]
fn the_sound_comes_back_after_a_restart_that_follows_a_faded_step() {
    assert!(
        after_a_forced_step(true) > 0,
        "5 to 10 s after the restart every packet is still silent"
    );
}

#[test]
fn the_sound_comes_back_after_a_stall_that_follows_a_resend_rate_step() {
    assert!(
        after_a_resend_rate_step(true) > 0,
        "5 to 10 s after the stall every packet is still silent"
    );
}
