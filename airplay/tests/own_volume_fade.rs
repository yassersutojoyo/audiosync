//! A speaker with `sv=true` gets its own encoding scaled by its volume
//! (P121). A change of that volume fades over one packet like the host's
//! master gain (P80); landing whole at a packet's first frame, it would
//! click on every volume key press.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use audiosync_airplay::sdp::Codec;
use audiosync_airplay::stream::SpeakerId;
use audiosync_airplay::volume::Volume;
use common::rig::{Rig, decode, host_frame, speaker};

/// The largest change of the applied gain between two neighbouring frames
/// the speaker played.
fn largest_gain_step(rig: &Rig, id: SpeakerId) -> f64 {
    let mut gains = BTreeMap::new();
    for packet in rig.audio(id) {
        let n = rig.frame_of(id, packet.header.timestamp) as u64;
        for (i, frame) in decode(Codec::Pcm, &packet.payload).iter().enumerate() {
            let source = host_frame(n + i as u64)[0];
            if source.unsigned_abs() >= 500 {
                gains.insert(n + i as u64, f64::from(frame[0]) / f64::from(source));
            }
        }
    }
    let mut largest: f64 = 0.0;
    let mut last: Option<(u64, f64)> = None;
    for (&n, &g) in &gains {
        if let Some((m, h)) = last
            && n - m <= 2
        {
            largest = largest.max((g - h).abs());
        }
        last = Some((n, g));
    }
    largest
}

fn own_speaker(rig: &mut Rig) -> SpeakerId {
    let mut config = speaker(1, Codec::Pcm);
    config.software_volume = Some(Volume::Db(0.0));
    rig.add(config)
}

// covers: P80
#[test]
fn control_a_master_gain_change_on_the_same_speaker_has_no_step() {
    let mut rig = Rig::with_host();
    let id = own_speaker(&mut rig);
    rig.run_for(Duration::from_secs(2));
    rig.stream.set_master_gain(0.1);
    rig.run_for(Duration::from_secs(1));
    let step = largest_gain_step(&rig, id);
    assert!(step < 0.05, "largest frame-to-frame gain step {step}");
}

// covers: P121
#[test]
fn an_own_volume_change_fades_like_the_master_gain() {
    let mut rig = Rig::with_host();
    let id = own_speaker(&mut rig);
    rig.run_for(Duration::from_secs(2));
    assert!(rig.stream.set_software_volume(id, Volume::Db(-20.0)));
    rig.run_for(Duration::from_secs(1));
    let step = largest_gain_step(&rig, id);
    assert!(
        step < 0.05,
        "largest frame-to-frame gain step {step}: the volume change lands as a click"
    );
}
