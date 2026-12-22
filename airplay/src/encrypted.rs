//! The encrypted form of AirPlay 1 (P59): a session's AES key and IV, the
//! key wrapped for the receiver, and the encryption of the audio payloads.

use std::fmt;

use aes::Aes128;
use aes::cipher::{BlockModeEncrypt, InnerIvInit, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use getrandom::SysRng;
use rsa::BoxedUint;
use sha1::Sha1;
use zeroize::Zeroizing;

use crate::ids::{Entropy, EntropyUnavailable, OsEntropy};

/// Bytes of the AES-128 key, of the IV and of the challenge.
pub const KEY_BYTES: usize = 16;

/// The public exponent of every receiver key.
const PUBLIC_EXPONENT: u32 = 65537;

/// The RSA public key a session's AES key is wrapped with: its 2048-bit
/// modulus, most significant byte first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceiverKey(pub [u8; 256]);

impl ReceiverKey {
    /// The key the receivers share, data from PipeWire's AirPlay sender (MIT,
    /// `THIRD_PARTY_NOTICES.md`).
    pub const SHARED: ReceiverKey = ReceiverKey([
        0xe7, 0xd7, 0x44, 0xf2, 0xa2, 0xe2, 0x78, 0x8b, 0x6c, 0x1f, 0x55, 0xa0, 0x8e, 0xb7, 0x05,
        0x44, 0xa8, 0xfa, 0x79, 0x45, 0xaa, 0x8b, 0xe6, 0xc6, 0x2c, 0xe5, 0xf5, 0x1c, 0xbd, 0xd4,
        0xdc, 0x68, 0x42, 0xfe, 0x3d, 0x10, 0x83, 0xdd, 0x2e, 0xde, 0xc1, 0xbf, 0xd4, 0x25, 0x2d,
        0xc0, 0x2e, 0x6f, 0x39, 0x8b, 0xdf, 0x0e, 0x61, 0x48, 0xea, 0x84, 0x85, 0x5e, 0x2e, 0x44,
        0x2d, 0xa6, 0xd6, 0x26, 0x64, 0xf6, 0x74, 0xa1, 0xf3, 0x04, 0x92, 0x9a, 0xde, 0x4f, 0x68,
        0x93, 0xef, 0x2d, 0xf6, 0xe7, 0x11, 0xa8, 0xc7, 0x7a, 0x0d, 0x91, 0xc9, 0xd9, 0x80, 0x82,
        0x2e, 0x50, 0xd1, 0x29, 0x22, 0xaf, 0xea, 0x40, 0xea, 0x9f, 0x0e, 0x14, 0xc0, 0xf7, 0x69,
        0x38, 0xc5, 0xf3, 0x88, 0x2f, 0xc0, 0x32, 0x3d, 0xd9, 0xfe, 0x55, 0x15, 0x5f, 0x51, 0xbb,
        0x59, 0x21, 0xc2, 0x01, 0x62, 0x9f, 0xd7, 0x33, 0x52, 0xd5, 0xe2, 0xef, 0xaa, 0xbf, 0x9b,
        0xa0, 0x48, 0xd7, 0xb8, 0x13, 0xa2, 0xb6, 0x76, 0x7f, 0x6c, 0x3c, 0xcf, 0x1e, 0xb4, 0xce,
        0x67, 0x3d, 0x03, 0x7b, 0x0d, 0x2e, 0xa3, 0x0c, 0x5f, 0xff, 0xeb, 0x06, 0xf8, 0xd0, 0x8a,
        0xdd, 0xe4, 0x09, 0x57, 0x1a, 0x9c, 0x68, 0x9f, 0xef, 0x10, 0x72, 0x88, 0x55, 0xdd, 0x8c,
        0xfb, 0x9a, 0x8b, 0xef, 0x5c, 0x89, 0x43, 0xef, 0x3b, 0x5f, 0xaa, 0x15, 0xdd, 0xe6, 0x98,
        0xbe, 0xdd, 0xf3, 0x59, 0x96, 0x03, 0xeb, 0x3e, 0x6f, 0x61, 0x37, 0x2b, 0xb6, 0x28, 0xf6,
        0x55, 0x9f, 0x59, 0x9a, 0x78, 0xbf, 0x50, 0x06, 0x87, 0xaa, 0x7f, 0x49, 0x76, 0xc0, 0x56,
        0x2d, 0x41, 0x29, 0x56, 0xf8, 0x98, 0x9e, 0x18, 0xa6, 0x35, 0x5b, 0xd8, 0x15, 0x97, 0x82,
        0x5e, 0x0f, 0xc8, 0x75, 0x34, 0x3e, 0xc7, 0x82, 0x11, 0x76, 0x25, 0xcd, 0xbf, 0x98, 0x44,
        0x7b,
    ]);

    /// RSA-OAEP with SHA-1 and an empty label (RFC 8017 §7.1).
    fn wrap(&self, message: &[u8]) -> rsa::Result<Vec<u8>> {
        rsa::PublicKey::new(
            BoxedUint::from_be_slice_vartime(&self.0),
            BoxedUint::from(PUBLIC_EXPONENT),
        )?
        .oaep_encrypt_with_rng::<Sha1, _>(&mut SysRng, message)
    }
}

/// The AES key and IV of one session, wiped when dropped. They never appear
/// in `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioKey {
    key: Zeroizing<[u8; KEY_BYTES]>,
    iv: Zeroizing<[u8; KEY_BYTES]>,
}

impl AudioKey {
    pub fn new(key: [u8; KEY_BYTES], iv: [u8; KEY_BYTES]) -> AudioKey {
        AudioKey {
            key: Zeroizing::new(key),
            iv: Zeroizing::new(iv),
        }
    }
}

impl fmt::Debug for AudioKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AudioKey(..)")
    }
}

/// What an encrypted session adds to its ANNOUNCE, fresh for each session.
pub struct Encryption {
    audio: AudioKey,
    wrapped: Vec<u8>,
    challenge: [u8; KEY_BYTES],
}

impl Encryption {
    /// Fails when the random source does, or for a `receiver` that is no
    /// usable RSA key.
    pub fn new(receiver: &ReceiverKey) -> Result<Encryption, EntropyUnavailable> {
        let mut audio = AudioKey::new([0; KEY_BYTES], [0; KEY_BYTES]);
        let mut challenge = [0; KEY_BYTES];
        OsEntropy.fill(audio.key.as_mut_slice())?;
        OsEntropy.fill(audio.iv.as_mut_slice())?;
        OsEntropy.fill(&mut challenge)?;
        let wrapped = receiver
            .wrap(audio.key.as_slice())
            .map_err(|_| EntropyUnavailable)?;
        Ok(Encryption {
            audio,
            wrapped,
            challenge,
        })
    }

    pub fn audio_key(&self) -> &AudioKey {
        &self.audio
    }

    /// The two lines after the last one of the SDP.
    pub(crate) fn sdp_lines(&self) -> String {
        format!(
            "a=rsaaeskey:{}\r\na=aesiv:{}\r\n",
            STANDARD_NO_PAD.encode(&self.wrapped),
            STANDARD_NO_PAD.encode(self.audio.iv.as_slice())
        )
    }

    /// The value of `Apple-Challenge`.
    pub(crate) fn challenge(&self) -> String {
        STANDARD_NO_PAD.encode(self.challenge)
    }
}

/// Encrypts the audio payloads of one session.
pub struct PayloadCipher {
    cipher: Aes128,
    iv: Zeroizing<[u8; KEY_BYTES]>,
}

impl fmt::Debug for PayloadCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PayloadCipher(..)")
    }
}

impl PayloadCipher {
    pub fn new(key: &AudioKey) -> PayloadCipher {
        PayloadCipher {
            cipher: Aes128::new((&*key.key).into()),
            iv: key.iv.clone(),
        }
    }

    /// AES-128-CBC from the session's IV over the whole blocks of `payload`;
    /// the 0 to 15 bytes after them stay as they are.
    pub fn encrypt(&self, payload: &mut [u8]) {
        let (blocks, _) = aes::Block::slice_as_chunks_mut(payload);
        cbc::Encryptor::inner_iv_init(&self.cipher, (&*self.iv).into()).encrypt_blocks(blocks);
    }
}
