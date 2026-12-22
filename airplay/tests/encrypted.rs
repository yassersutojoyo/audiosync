//! The keys and the payload encryption of the encrypted AirPlay 1 form (P59),
//! without a receiver; `old_speaker.rs` plays it to a fake one.

mod common;

use std::time::Duration;

use audiosync_airplay::encrypted::{AudioKey, Encryption, PayloadCipher, ReceiverKey};
use audiosync_airplay::rtp::{RESEND_PREFIX_BYTES, ResendRequest};
use audiosync_airplay::sdp::Codec;
use audiosync_airplay::stream::{PacketKind, SpeakerConfig};
use common::rig::{Rig, speaker};
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// covers: P59
#[test]
fn the_receivers_key_is_the_one_the_spec_gives() {
    assert_eq!(
        hex(&Sha256::digest(ReceiverKey::SHARED.0)),
        "bcab8f192eb454017f0cad661cb3da4b58ead76d09737eb8ad9dcd9a565791d0"
    );
    let sessions = [(); 2].map(|()| Encryption::new(&ReceiverKey::SHARED).expect("wrapped"));
    assert_ne!(
        sessions[0].audio_key(),
        sessions[1].audio_key(),
        "fresh keys for each session"
    );
}

// The first two blocks of NIST SP 800-38A F.2.1, then a part of a block.
// covers: P59
#[test]
fn a_payload_is_encrypted_from_the_iv_each_time_and_its_tail_stays() {
    let key = 0x2b7e_1516_28ae_d2a6_abf7_1588_09cf_4f3c_u128;
    let iv = 0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f_u128;
    let cipher = PayloadCipher::new(&AudioKey::new(key.to_be_bytes(), iv.to_be_bytes()));
    let clear = [
        &0x6bc1_bee2_2e40_9f96_e93d_7e11_7393_172a_u128.to_be_bytes()[..],
        &0xae2d_8a57_1e03_ac9c_9eb7_6fac_45af_8e51_u128.to_be_bytes(),
        b"a tail of 15 by",
    ]
    .concat();
    for _ in 0..2 {
        let mut payload = clear.clone();
        cipher.encrypt(&mut payload);
        assert_eq!(
            hex(&payload[..32]),
            "7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2"
        );
        assert_eq!(payload[32..], clear[32..]);
    }
}

// covers: P59, P80, P87
#[test]
fn only_the_encrypted_speakers_payloads_change_and_a_resend_repeats_them() {
    let key = AudioKey::new([7; 16], [9; 16]);
    let mut rig = Rig::with_host();
    let before = rig.add(speaker(1, Codec::Alac));
    let encrypted = rig.add(SpeakerConfig {
        encryption: Some(key.clone()),
        ..speaker(2, Codec::Alac)
    });
    let after = rig.add(speaker(3, Codec::Alac));
    rig.run_for(Duration::from_secs(2));

    let cipher = PayloadCipher::new(&key);
    let (before, sent, after) = (rig.audio(before), rig.audio(encrypted), rig.audio(after));
    assert!(sent.len() > 200);
    for ((before, sent), after) in before.iter().zip(&sent).zip(&after) {
        assert_eq!(before.payload, after.payload, "the plain speakers' packet");
        let mut payload = before.payload.clone();
        cipher.encrypt(&mut payload);
        assert_ne!(payload, before.payload);
        assert_eq!(sent.payload, payload);
    }

    let first = rig
        .of(encrypted)
        .into_iter()
        .rfind(|sent| sent.transmit.kind == PacketKind::Audio)
        .expect("a packet")
        .transmit
        .bytes
        .clone();
    let request = ResendRequest {
        seq: 1,
        first: u16::from_be_bytes([first[2], first[3]]),
        count: 1,
    };
    let start = rig.sent.len();
    rig.stream
        .handle_control_packet(encrypted, &request.encode(), rig.now);
    rig.drain();
    let resent = rig.sent[start..]
        .iter()
        .find(|sent| sent.transmit.kind == PacketKind::Resend)
        .expect("a resend");
    assert_eq!(resent.transmit.bytes[RESEND_PREFIX_BYTES..], first);
}
