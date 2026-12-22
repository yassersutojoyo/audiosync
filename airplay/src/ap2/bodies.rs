//! The binary property list bodies of the AirPlay 2 session (P41 to P44,
//! P106, P164): what the sender writes into `/info`, the session and stream
//! SETUP, SETPEERS and TEARDOWN, and the values it reads from the answers.
//! A value of an unexpected type in an answer is ignored as if it were
//! absent (P41).

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::net::IpAddr;

use plist::{Dictionary, Integer, Value};

use crate::discovery::txt::{AirPlayTxt, Txt};
use crate::discovery::{DeviceId, Features};
use crate::latency;

pub const PLIST_CONTENT_TYPE: &str = "application/x-apple-binary-plist";
pub const PEERS_CONTENT_TYPE: &str = "/peer-list-changed";
pub const PROTOCOL_VERSION_HEADER: &str = "X-Apple-ProtocolVersion";
/// The name and model the sender gives itself (P43).
pub const SENDER_NAME: &str = "AudioSync";
/// Realtime audio (P44); 103, buffered audio, is never set up (P168).
pub const STREAM_TYPE_REALTIME: i64 = 96;
/// ALAC (P44).
pub const COMPRESSION_ALAC: i64 = 2;
/// ALAC at 44 100 Hz, 16-bit stereo (P44).
pub const AUDIO_FORMAT_ALAC_44100_16_2: i64 = 0x40000;
pub const FRAMES_PER_PACKET: i64 = 352;
pub const SAMPLE_RATE: i64 = 44_100;
/// The latencies of the published capture, in frames (P44).
pub const LATENCY_MIN: i64 = 11_025;
pub const LATENCY_MAX: i64 = 88_200;
/// Bytes of the stream key `shk` (P44, P156).
pub const STREAM_KEY_BYTES: usize = 32;
/// The largest answer body read as a property list. Answers are small
/// dictionaries; a cap this low also bounds how deep a hostile body can
/// nest, so reading and dropping it fit the driver thread's stack.
pub const MAX_PLIST_BYTES: usize = 8 * 1024;
const PLIST_READ_BUDGET: usize = 8 * MAX_PLIST_BYTES;
const BINARY_MAGIC: &[u8] = b"bplist00";

/// The timing a session SETUP asks for (P104, P157).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timing {
    Ntp,
    Ptp,
}

/// The sender's PTP clock as a session SETUP names it (P159, P164). It
/// comes from the PTP service, which the host doesn't run yet; without it a
/// session asks for NTP only (P157).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtpPeer {
    /// The 8-byte clock identity, 0xFFFF then 6 random bytes (P159).
    pub clock_id: u64,
    /// A random UUID string made when the PTP service starts (P164).
    pub id: String,
}

/// A random UUID (RFC 9562 version 4) in lowercase text form.
pub fn uuid_text(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0F) | 0x40;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The device ID of `deviceID` and `macAddress` (P5, P43): six random bytes
/// in colon form, marked as a locally administered unicast address so it
/// can't be mistaken for a hardware one.
pub fn device_id_text(mut bytes: [u8; 6]) -> String {
    bytes[0] = (bytes[0] | 0x02) & !0x01;
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn int(value: i64) -> Value {
    Value::Integer(Integer::from(value))
}

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn dict(entries: Vec<(&str, Value)>) -> Dictionary {
    let mut dictionary = Dictionary::new();
    for (key, value) in entries {
        dictionary.insert(key.to_owned(), value);
    }
    dictionary
}

/// A value as a binary property list. Writing to memory fails only on
/// values the plist format can't hold, which these builders never make.
pub fn binary(value: Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = value.to_writer_binary(&mut bytes);
    bytes
}

/// The body of the first `/info`: {`qualifier`: [`txtAirPlay`]} (P41).
pub fn info_request() -> Vec<u8> {
    binary(Value::Dictionary(dict(vec![(
        "qualifier",
        Value::Array(vec![text("txtAirPlay")]),
    )])))
}

/// What the sender identifies itself with in the session SETUP (P43).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSetupBody<'a> {
    pub device_id: &'a str,
    pub session_uuid: &'a str,
    pub group_uuid: &'a str,
    /// The sender's timing port, sent under NTP (P43).
    pub timing_port: u16,
    pub timing: Timing,
    /// The PTP clock and the sender's own address on the connection, sent
    /// under PTP (P164).
    pub ptp: Option<(&'a PtpPeer, IpAddr)>,
}

/// The session SETUP body (P43, P164): `et` 0 and no `ekey` or `eiv`; NTP
/// with the sender's `timingPort`, or PTP with `timingPeerInfo` and
/// `timingPeerList` and no `timingPort`.
pub fn session_setup(body: &SessionSetupBody<'_>) -> Vec<u8> {
    let mut entries = vec![
        ("deviceID", text(body.device_id)),
        ("macAddress", text(body.device_id)),
        ("sessionUUID", text(body.session_uuid)),
        ("name", text(SENDER_NAME)),
        ("model", text(SENDER_NAME)),
        ("sourceVersion", text(crate::VERSION)),
        ("groupUUID", text(body.group_uuid)),
        ("groupContainsGroupLeader", Value::Boolean(false)),
        ("isMultiSelectAirPlay", Value::Boolean(false)),
        ("et", int(0)),
    ];
    match (body.timing, body.ptp) {
        (Timing::Ptp, Some((peer, local))) => {
            let info = Value::Dictionary(dict(vec![
                (
                    "Addresses",
                    Value::Array(vec![text(&local.to_canonical().to_string())]),
                ),
                ("ID", text(&peer.id)),
                ("DeviceType", int(0)),
                // The clock identity's 64 bits, which a plist reads as a
                // signed integer (P164).
                ("ClockID", int(peer.clock_id as i64)),
                ("SupportsClockPortMatchingOverride", Value::Boolean(false)),
            ]));
            entries.push(("timingProtocol", text("PTP")));
            entries.push(("timingPeerList", Value::Array(vec![info.clone()])));
            entries.push(("timingPeerInfo", info));
        }
        _ => {
            entries.push(("timingProtocol", text("NTP")));
            entries.push(("timingPort", int(i64::from(body.timing_port))));
        }
    }
    binary(Value::Dictionary(dict(entries)))
}

/// The stream SETUP body (P44): one realtime ALAC stream with the stream
/// key, the sender's control port and the session ID as
/// `streamConnectionID`; `latencyMin` drops to the stream's Lf
/// `latency_frames` when that is below the capture's.
pub fn stream_setup(
    stream_key: &[u8; STREAM_KEY_BYTES],
    control_port: u16,
    session_id: u32,
    latency_frames: u32,
) -> Vec<u8> {
    let stream = dict(vec![
        ("type", int(STREAM_TYPE_REALTIME)),
        ("ct", int(COMPRESSION_ALAC)),
        ("audioFormat", int(AUDIO_FORMAT_ALAC_44100_16_2)),
        ("spf", int(FRAMES_PER_PACKET)),
        ("shk", Value::Data(stream_key.to_vec())),
        ("controlPort", int(i64::from(control_port))),
        (
            "latencyMin",
            int(LATENCY_MIN.min(i64::from(latency_frames))),
        ),
        ("latencyMax", int(LATENCY_MAX)),
        ("isMedia", Value::Boolean(true)),
        ("audioMode", text("default")),
        ("sr", int(SAMPLE_RATE)),
        ("supportsDynamicStreamID", Value::Boolean(false)),
        ("streamConnectionID", int(i64::from(session_id))),
    ]);
    binary(Value::Dictionary(dict(vec![(
        "streams",
        Value::Array(vec![Value::Dictionary(stream)]),
    )])))
}

/// SETPEERS (P106, P165): the receiver's address first, then the sender's.
pub fn peers(receiver: IpAddr, sender: &[IpAddr]) -> Vec<u8> {
    peers_with_members(receiver, &[], sender)
}

/// SETPEERS to a member of a target (P179): the member, the other members,
/// then the sender.
pub fn peers_with_members(receiver: IpAddr, members: &[IpAddr], sender: &[IpAddr]) -> Vec<u8> {
    let addresses = std::iter::once(&receiver)
        .chain(members)
        .chain(sender)
        .map(|address| text(&address.to_canonical().to_string()))
        .collect();
    binary(Value::Array(addresses))
}

/// The TEARDOWN of the stream: {`streams`: [{`type`: 96, `streamID`: id}]}
/// (P42).
pub fn stream_teardown(stream_id: i64) -> Vec<u8> {
    let stream = dict(vec![
        ("type", int(STREAM_TYPE_REALTIME)),
        ("streamID", int(stream_id)),
    ]);
    binary(Value::Dictionary(dict(vec![(
        "streams",
        Value::Array(vec![Value::Dictionary(stream)]),
    )])))
}

/// The TEARDOWN of the session: an empty dictionary (P42).
pub fn session_teardown() -> Vec<u8> {
    binary(Value::Dictionary(Dictionary::new()))
}

struct Budgeted<'a> {
    cursor: Cursor<&'a [u8]>,
    left: usize,
}

impl Read for Budgeted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 && !buf.is_empty() {
            return Err(io::Error::other("the plist read budget is spent"));
        }
        let len = buf.len().min(self.left);
        let count = self.cursor.read(&mut buf[..len])?;
        self.left -= count;
        Ok(count)
    }
}

impl Seek for Budgeted<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

/// A binary property list body as a dictionary, or `None` for anything
/// else: another format, a body over [`MAX_PLIST_BYTES`], or one whose
/// reading runs past the budget. Only the binary format is read, the one
/// AirPlay 2 bodies use, so the text parsers never see a receiver's bytes.
pub fn read_dictionary(body: &[u8]) -> Option<Dictionary> {
    if body.len() > MAX_PLIST_BYTES || !body.starts_with(BINARY_MAGIC) {
        return None;
    }
    let mut reader = Budgeted {
        cursor: Cursor::new(body),
        left: PLIST_READ_BUDGET,
    };
    Value::from_reader(&mut reader)
        .ok()
        .and_then(Value::into_dictionary)
}

fn unsigned(dictionary: &Dictionary, key: &str) -> Option<u64> {
    dictionary.get(key)?.as_unsigned_integer()
}

fn port(dictionary: &Dictionary, key: &str) -> Option<u16> {
    u16::try_from(unsigned(dictionary, key)?).ok()
}

fn string(dictionary: &Dictionary, key: &str) -> Option<String> {
    dictionary.get(key)?.as_string().map(str::to_owned)
}

/// The values the sender takes from an `/info` answer (P41).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InfoAnswer {
    pub features: Option<Features>,
    /// `statusFlags`, or the TXT `flags` (`sf` for `txtRAOP`) when the
    /// answer carries only the TXT record (P61).
    pub status_flags: Option<u64>,
    /// Who answers: the TXT `deviceid` (P9).
    pub device_id: Option<DeviceId>,
    pub name: Option<String>,
    pub model: Option<String>,
    pub source_version: Option<String>,
    /// From the second `/info`.
    pub initial_volume: Option<f64>,
    /// The largest usable `outputLatencyMicros` of `audioLatencies` (P197).
    pub audio_latencies_us: Option<u64>,
}

/// A TXT record in DNS wire form: each string a length byte, then the
/// string. A length that runs past the end drops the rest.
pub(crate) fn wire_strings(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut strings = Vec::new();
    while let Some((&length, rest)) = bytes.split_first() {
        let length = usize::from(length);
        if rest.len() < length {
            break;
        }
        let (string, rest) = rest.split_at(length);
        strings.push(string);
        bytes = rest;
    }
    strings
}

/// Reads an `/info` answer: the dictionary of values, or a dictionary whose
/// useful entry is `txtAirPlay` (or `txtRAOP`), the TXT record parsed as
/// P11 says. Anything unreadable gives an answer without values.
pub fn read_info(body: &[u8]) -> InfoAnswer {
    let Some(dictionary) = read_dictionary(body) else {
        return InfoAnswer::default();
    };
    let mut answer = InfoAnswer {
        features: unsigned(&dictionary, "features").map(Features::from_info),
        status_flags: unsigned(&dictionary, "statusFlags"),
        device_id: None,
        name: string(&dictionary, "name"),
        model: string(&dictionary, "model"),
        source_version: string(&dictionary, "sourceVersion"),
        initial_volume: dictionary.get("initialVolume").and_then(|value| {
            value
                .as_real()
                .or_else(|| value.as_signed_integer().map(|v| v as f64))
        }),
        audio_latencies_us: latency::read_audio_latencies(&dictionary),
    };
    if let Some(data) = dictionary.get("txtAirPlay").and_then(Value::as_data) {
        let txt = AirPlayTxt::read(&Txt::parse(&wire_strings(data)));
        answer.device_id = txt.device_id;
        answer.features = answer.features.or(txt.features);
        answer.status_flags = answer
            .status_flags
            .or(txt.flags.map(|flags| u64::from(flags.0)));
        answer.model = answer.model.or(txt.model);
        answer.source_version = answer.source_version.or(txt.source_version);
    } else if let Some(data) = dictionary.get("txtRAOP").and_then(Value::as_data) {
        let txt = Txt::parse(&wire_strings(data));
        answer.features = answer.features.or(txt.features("ft"));
        answer.status_flags = answer
            .status_flags
            .or(txt.status_flags("sf").map(|flags| u64::from(flags.0)));
    }
    answer
}

/// What the session SETUP answer gives (P43, P70, P164).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionSetupAnswer {
    pub event_port: Option<u16>,
    pub timing_port: Option<u16>,
    /// The receiver's `timingPeerInfo`, recorded under PTP (P164).
    pub timing_peer_info: Option<Dictionary>,
}

pub fn read_session_setup(body: &[u8]) -> SessionSetupAnswer {
    let Some(dictionary) = read_dictionary(body) else {
        return SessionSetupAnswer::default();
    };
    SessionSetupAnswer {
        event_port: port(&dictionary, "eventPort"),
        timing_port: port(&dictionary, "timingPort"),
        timing_peer_info: dictionary
            .get("timingPeerInfo")
            .and_then(Value::as_dictionary)
            .cloned(),
    }
}

/// What the stream SETUP answer gives for the stream (P44).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamSetupAnswer {
    pub data_port: Option<u16>,
    pub control_port: Option<u16>,
    pub stream_id: Option<i64>,
    /// `arrivalToRenderLatencyMs` in microseconds (P198).
    pub arrival_to_render_us: Option<u64>,
}

pub fn read_stream_setup(body: &[u8]) -> StreamSetupAnswer {
    let Some(dictionary) = read_dictionary(body) else {
        return StreamSetupAnswer::default();
    };
    let arrival_to_render_us = latency::read_arrival_to_render(&dictionary);
    let stream = dictionary
        .get("streams")
        .and_then(Value::as_array)
        .and_then(|streams| streams.first())
        .and_then(Value::as_dictionary);
    let Some(stream) = stream else {
        return StreamSetupAnswer {
            arrival_to_render_us,
            ..StreamSetupAnswer::default()
        };
    };
    StreamSetupAnswer {
        data_port: port(stream, "dataPort"),
        control_port: port(stream, "controlPort"),
        stream_id: stream.get("streamID").and_then(Value::as_signed_integer),
        arrival_to_render_us,
    }
}

/// The longest [`trace_text`], in bytes.
pub const TRACE_LIMIT: usize = 2048;

/// A body as one line for a debug log: a binary plist dictionary as its
/// values, printable UTF-8 as quoted text, anything else as hex, cut to
/// [`TRACE_LIMIT`] bytes.
pub fn trace_text(body: &[u8]) -> String {
    if body.is_empty() {
        return "(empty)".to_owned();
    }
    let text = if let Some(dictionary) = read_dictionary(body) {
        format!("plist {dictionary:?}")
    } else if let Ok(text) = std::str::from_utf8(body)
        && !text
            .chars()
            .any(|c| c.is_control() && !c.is_ascii_whitespace())
    {
        format!("text {text:?}")
    } else {
        let mut hex = format!("hex[{}] ", body.len());
        for byte in body.iter().take(TRACE_LIMIT / 2) {
            hex.push_str(&format!("{byte:02x}"));
        }
        hex
    };
    cut_trace(text, body.len())
}

fn cut_trace(mut text: String, body_len: usize) -> String {
    if text.len() <= TRACE_LIMIT {
        return text;
    }
    let suffix = format!(" ... ({body_len} bytes)");
    let mut end = TRACE_LIMIT - suffix.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(&suffix);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_text_reads_a_binary_plist_as_values() {
        let mut dictionary = Dictionary::new();
        dictionary.insert("volume".to_owned(), Value::Real(-12.5));
        let mut body = Vec::new();
        Value::Dictionary(dictionary)
            .to_writer_binary(&mut body)
            .expect("a plist");
        let text = trace_text(&body);
        assert!(text.starts_with("plist "), "{text}");
        assert!(text.contains("volume") && text.contains("-12.5"), "{text}");
    }

    #[test]
    fn trace_text_quotes_text_and_hexes_the_rest() {
        assert_eq!(trace_text(b""), "(empty)");
        assert_eq!(
            trace_text(b"volume: -20.0\r\n"),
            "text \"volume: -20.0\\r\\n\""
        );
        assert_eq!(trace_text(&[0, 1, 0xab]), "hex[3] 0001ab");
    }

    #[test]
    fn trace_text_stays_within_the_limit() {
        let text = trace_text(&[0xff; 5000]);
        assert!(text.len() <= TRACE_LIMIT, "{}", text.len());
        assert!(text.ends_with(" ... (5000 bytes)"), "{text}");
        let text = trace_text("é".repeat(3000).as_bytes());
        assert!(text.len() <= TRACE_LIMIT, "{}", text.len());
        assert!(text.ends_with(" ... (6000 bytes)"), "{text}");
    }
}
