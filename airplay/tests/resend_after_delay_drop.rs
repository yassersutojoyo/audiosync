//! A resend request is judged by the delay its packet was sent under. Right
//! after a delay decrease, a request for a packet that has not played yet
//! is no gap: judged by the new delay it would step Lf up (P200), though the
//! speaker played nothing without a packet.

mod common;

use std::time::Duration;

use audiosync_airplay::rtp::ResendRequest;
use audiosync_airplay::sdp::Codec;
use audiosync_airplay::stream::StreamConfig;
use common::rig::{Host, Rig, speaker};

const LOW: u32 = 4_410;

fn run_to(rig: &mut Rig, seconds: f64) {
    let end = rig.instant(seconds);
    rig.run_for(end.saturating_duration_since(rig.now));
}

/// Plays with a 600 ms delay, optionally lowers it to 0 at 2 s, and at
/// 2.27 s (after the change applied at 2.25 s) asks again for the newest
/// packet sent by 2.24 s, which plays about 0.1 s after it was sent. Returns
/// Lf after a quiet run (3.5 s to 4 s) and the request's play margin.
fn run(lower_delay: bool) -> (u32, f64) {
    let mut rig = Rig::new(StreamConfig {
        latency_frames: LOW,
        input_frames: 4 * 44_100,
        ..StreamConfig::default()
    });
    let mut host = Host::new(0.0);
    host.quiet = Some((176_400, 22_050));
    rig.host = Some(host);
    let mut config = speaker(1, Codec::Alac);
    config.delay = Duration::from_millis(600);
    let id = rig.add(config);
    run_to(&mut rig, 2.0);
    if lower_delay {
        rig.stream.set_delay(id, Duration::ZERO, rig.now);
    }
    run_to(&mut rig, 2.24);
    let asked = rig.audio(id).last().cloned().expect("audio");
    run_to(&mut rig, 2.27);
    // Still ahead of its play time on the speaker: sent at `asked.at`, heard
    // L - M - 351 frames later.
    let ahead = asked.at + rig.latency() - asked.margin - 351.0 / 44_100.0 - rig.t();
    let request = ResendRequest {
        seq: 1,
        first: asked.header.seq,
        count: 1,
    };
    rig.stream
        .handle_control_packet(id, &request.encode(), rig.now);
    rig.drain();
    run_to(&mut rig, 6.0);
    (rig.stream.latency_frames(), ahead)
}

// covers: P200
#[test]
fn control_a_request_in_time_without_a_delay_change_keeps_lf() {
    let (lf, ahead) = run(false);
    assert!(ahead > 0.0, "the packet had not played: {ahead}");
    assert_eq!(lf, LOW);
}

// covers: P200
#[test]
fn a_request_in_time_right_after_a_delay_decrease_keeps_lf() {
    let (lf, ahead) = run(true);
    assert!(ahead > 0.0, "the packet had not played: {ahead}");
    assert_eq!(lf, LOW, "a request still in time stepped Lf up");
}
