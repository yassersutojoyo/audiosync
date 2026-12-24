//! The HTTP server the device fetches the stream from (C55 to C61, C64).
//!
//! One listener on the local address of the channel, one random path per
//! session, one stream response at a time, or for a group one per source
//! address (C103). A pump thread takes 20 ms blocks from the host's ring at
//! real-time pace and queues them for each response; each connection runs
//! on its own thread.

#[cfg(test)]
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::{AudioReader, Codec, FRAME_BYTES, StreamFormat};
use crate::group::GroupRecords;
use crate::worker;

/// The queue in front of a reader that doesn't keep up (C64).
pub const QUEUE_LIMIT: Duration = Duration::from_secs(2);
/// One block of audio on the wire (C64).
pub const BLOCK: Duration = Duration::from_millis(20);
/// Audio the ring may hold beyond what real time allows before the oldest
/// is dropped: the host's clock running ahead of the pump's.
const RING_BACKLOG: Duration = Duration::from_millis(100);
/// How far the ring may fall behind real time before silence fills in, as
/// when the host's input stops (C52).
const UNDERRUN: Duration = Duration::from_millis(100);
const ACCEPT_POLL: Duration = Duration::from_millis(20);
/// The whole request head must arrive within this, however it trickles.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections served at once for a single device: the stream, its
/// replacement (C61), artwork; a group serves more (C103).
const MAX_CONNECTIONS: usize = 4;
/// The most responses a group serves at once: its leader and every member
/// the member list keeps.
const MAX_GROUP_RESPONSES: usize = crate::group::MAX_GROUP_MEMBERS + 1;
/// How long a refused connection is kept open to read the rest of its
/// request, so the close is not a reset that would lose the answer.
const REFUSED_LINGER: Duration = Duration::from_secs(1);
/// Refused connections kept lingering at once; the oldest is closed first.
const MAX_REFUSED: usize = 16;
/// How long a stop waits for the connection threads (C87).
const STOP_GRACE: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Audio the stream socket's send buffer holds at most (C64), so a device
/// that stops reading fills the queue the sender sees and drops from, not a
/// kernel buffer that would play seconds late. Linux doubles the value set;
/// on macOS and Windows a set value turns the buffer's autotuning off.
const SEND_BUFFER: Duration = Duration::from_millis(200);
const MAX_REQUEST: usize = 8 * 1024;
/// Server events kept for a host that doesn't poll.
pub const MAX_SERVER_EVENTS: usize = 64;
/// The largest artwork the device takes (C53).
pub const MAX_ARTWORK: (u32, u32) = (1280, 720);

/// Why the stream server could not start or take artwork.
#[derive(Debug)]
pub enum StreamError {
    /// No listener on the channel's local address (C56).
    Bind(io::Error),
    /// No randomness for the path token (C57); a guessable token is never
    /// used instead.
    Random,
    /// Artwork that is not PNG or JPEG.
    ArtworkFormat,
    /// Artwork larger than [`MAX_ARTWORK`] (C53).
    ArtworkTooLarge { width: u32, height: u32 },
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamError::Bind(error) => write!(f, "could not open the stream server: {error}"),
            StreamError::Random => f.write_str("no randomness for the stream address"),
            StreamError::ArtworkFormat => f.write_str("artwork must be PNG or JPEG"),
            StreamError::ArtworkTooLarge { width, height } => {
                write!(f, "artwork of {width}x{height} is larger than 1280x720")
            }
        }
    }
}

impl std::error::Error for StreamError {}

/// What the server reports for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerEvent {
    /// A stream `GET` or `HEAD`, with what the device asked for (G6); a
    /// `Range` header is ignored (C60).
    Fetch {
        from: IpAddr,
        head: bool,
        headers: FetchHeaders,
    },
    /// A request answered with an error status: 403 (C58), 404 (C57), 405,
    /// or 503 when the connections a session serves at once are open already.
    Refused { from: IpAddr, status: u16 },
    /// A stream response ended.
    ResponseEnded(ResponseEnd),
    /// The listener failed; the server stops accepting.
    AcceptFailed(String),
    /// The input has stayed silent for `held_ms` of stream time, the
    /// pause of a player at the source as one case.
    InputSilent { held_ms: u64 },
    /// Sound is back after `silent_ms` of silence that [`ServerEvent::InputSilent`] logged.
    InputSound { silent_ms: u64 },
    /// The system keeps the stream's threads at normal priority (C144).
    PriorityRefused,
}

/// The request headers of a stream fetch, for the log (G6): the names,
/// but only the values that tell a device's behavior apart. Other values,
/// such as a `Referer` holding the stream URL, are never kept. Kept text is
/// percent-decoded, the path token in any case is replaced, and text that
/// still holds a run of [`MAX_HEX_RUN`] hex digits is replaced whole (a
/// plain decimal byte range excepted), so a token split across several
/// names never reaches the log either.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FetchHeaders {
    /// Header names in request order, at most [`MAX_LOGGED_NAMES`].
    pub names: Vec<String>,
    /// Names past [`MAX_LOGGED_NAMES`].
    pub more: usize,
    pub user_agent: Option<String>,
    pub range: Option<String>,
    pub icy_metadata: Option<String>,
}

/// Header names a fetch keeps for the log; a hostile client could send
/// hundreds in one 8 KiB request.
pub const MAX_LOGGED_NAMES: usize = 24;
/// Characters kept of one header name or value.
pub const MAX_LOGGED_TEXT: usize = 96;
/// Hex digits in a row that make a kept name or value `<redacted>`.
pub const MAX_HEX_RUN: usize = 8;

impl FetchHeaders {
    pub(crate) fn parse<'a>(lines: impl Iterator<Item = &'a str>) -> FetchHeaders {
        let mut headers = FetchHeaders::default();
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim();
            let slot = if name.eq_ignore_ascii_case("user-agent") {
                Some(&mut headers.user_agent)
            } else if name.eq_ignore_ascii_case("range") {
                Some(&mut headers.range)
            } else if name.eq_ignore_ascii_case("icy-metadata") {
                Some(&mut headers.icy_metadata)
            } else {
                None
            };
            if let Some(slot) = slot.filter(|slot| slot.is_none()) {
                *slot = Some(value.trim().to_owned());
            }
            if headers.names.len() < MAX_LOGGED_NAMES {
                headers.names.push(name.to_owned());
            } else {
                headers.more += 1;
            }
        }
        headers
    }

    /// Scrubs `token` before capping, so a cut never leaves part of it.
    pub(crate) fn for_log(mut self, token: &str) -> FetchHeaders {
        let scrub = |text: &mut String, is_range: bool| {
            *text = replace_ignoring_case(&percent_decoded(text), token, "<token>");
            if has_hex_run(text) && !(is_range && is_byte_range(text)) {
                *text = "<redacted>".to_owned();
            }
            if text.chars().count() > MAX_LOGGED_TEXT {
                *text = text.chars().take(MAX_LOGGED_TEXT).collect();
            }
        };
        self.names.iter_mut().for_each(|name| scrub(name, false));
        [&mut self.user_agent, &mut self.icy_metadata]
            .into_iter()
            .flatten()
            .for_each(|value| scrub(value, false));
        if let Some(range) = &mut self.range {
            scrub(range, true);
        }
        self
    }
}

/// Decoding passes a logged header gets. Each pass undoes one level of
/// `%25`, so without a cap an 8 KiB header nested thousands deep costs
/// thousands of passes.
const MAX_DECODE_PASSES: usize = 8;

/// Decodes `%XX` escapes until none is left, so a token escaped twice is
/// found too. Text still escaped after [`MAX_DECODE_PASSES`] could hide the
/// token, so it is redacted whole.
fn percent_decoded(text: &str) -> String {
    let mut text = text.to_owned();
    for _ in 0..MAX_DECODE_PASSES {
        let bytes = text.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let digit = |at: usize| {
                bytes
                    .get(at)
                    .and_then(|byte| char::from(*byte).to_digit(16))
            };
            match (bytes[index], digit(index + 1), digit(index + 2)) {
                (b'%', Some(high), Some(low)) => {
                    decoded.push((high * 16 + low) as u8);
                    index += 3;
                }
                (byte, _, _) => {
                    decoded.push(byte);
                    index += 1;
                }
            }
        }
        if decoded.len() == bytes.len() {
            return text;
        }
        text = String::from_utf8_lossy(&decoded).into_owned();
    }
    "<redacted>".to_owned()
}

fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_owned();
    }
    // ASCII lowercasing keeps every byte offset, so matches index `text` too.
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in lower.match_indices(&needle.to_ascii_lowercase()) {
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = at + needle.len();
    }
    out.push_str(&text[last..]);
    out
}

/// `bytes=<digits>-<digits?>`, comma-separated: decimal offsets cannot
/// carry the hex token, and they are what the debug line is read for.
fn is_byte_range(text: &str) -> bool {
    let Some(ranges) = text.strip_prefix("bytes=") else {
        return false;
    };
    let decimal = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    ranges.split(',').all(|range| {
        range
            .trim()
            .split_once('-')
            .is_some_and(|(first, last)| !first.is_empty() && decimal(first) && decimal(last))
    })
}

fn has_hex_run(text: &str) -> bool {
    let mut run = 0;
    text.bytes().any(|byte| {
        run = if byte.is_ascii_hexdigit() { run + 1 } else { 0 };
        run >= MAX_HEX_RUN
    })
}

/// How a stream response ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseEnd {
    /// The device closed or reset the connection: normal, not an error
    /// (C61).
    ClosedByDevice,
    /// A newer `GET` took over (C61).
    Replaced,
    /// The server stopped.
    Stopped,
    /// The encoder failed; the device may fetch again.
    EncodeFailed,
}

/// Counters the session reads for its diagnostics (C78, C79, C85).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamStats {
    /// Stream `GET`s so far.
    pub fetches: u64,
    /// Audio frames written to responses.
    pub frames_sent: u64,
    /// Frames dropped: queue overflow (C64) and ring backlog.
    pub frames_dropped: u64,
    /// The part of `frames_dropped` that a full response queue dropped (C64).
    pub queue_frames_dropped: u64,
    /// Frames waiting in the queue now.
    pub frames_queued: u64,
    /// Whether a stream response is open now.
    pub streaming: bool,
    /// Silent frames the pump sent because the ring ran dry for longer than
    /// the underrun wait (C52).
    pub underrun_frames: u64,
}

/// The blocks waiting for the response, capped at a duration of audio
/// with the oldest dropped first (C64).
#[derive(Debug)]
pub struct BlockQueue {
    blocks: VecDeque<Vec<u8>>,
    frames: usize,
    limit_frames: usize,
    dropped: u64,
}

impl BlockQueue {
    pub fn new(limit_frames: usize) -> BlockQueue {
        BlockQueue {
            blocks: VecDeque::new(),
            frames: 0,
            limit_frames,
            dropped: 0,
        }
    }

    /// Queues one block of whole frames, dropping the oldest beyond the
    /// limit.
    pub fn push(&mut self, block: Vec<u8>) {
        self.frames += block.len() / FRAME_BYTES;
        self.blocks.push_back(block);
        while self.frames > self.limit_frames {
            let Some(oldest) = self.blocks.pop_front() else {
                break;
            };
            let frames = oldest.len() / FRAME_BYTES;
            self.frames -= frames;
            self.dropped += frames as u64;
        }
    }

    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let block = self.blocks.pop_front()?;
        self.frames -= block.len() / FRAME_BYTES;
        Some(block)
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// Frames dropped on overflow so far.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.frames = 0;
    }
}

struct Artwork {
    path: String,
    content_type: &'static str,
    bytes: Arc<Vec<u8>>,
}

#[derive(Debug)]
struct Response {
    id: u64,
    from: IpAddr,
    queue: BlockQueue,
}

/// What [`Responses::pop`] found for a response.
#[derive(Debug, PartialEq, Eq)]
pub enum Popped {
    /// The next block; `primary` when the response is the oldest open one,
    /// whose audio the diagnostics count.
    Block {
        block: Vec<u8>,
        primary: bool,
    },
    Empty,
    /// The response was ended by a newer one (C61, C103).
    Ended,
}

/// The open stream responses and their queues. A new `GET` ends the older
/// response it replaces: for a single device every older one (C61); for a
/// group only the one from the same address, and beyond the group's limit
/// (one per known member plus one) the oldest (C103).
#[derive(Debug)]
pub struct Responses {
    open: Vec<Response>,
    next_id: u64,
    queue_frames: usize,
    /// `None` for a single device.
    group_limit: Option<usize>,
    /// Frames the oldest response's queue dropped, over the session (C64).
    dropped: u64,
    /// The address a single device's stream URL belongs to (C118).
    owner: Option<IpAddr>,
}

impl Responses {
    /// Each response queues up to `queue_frames` frames (C64).
    pub fn new(queue_frames: usize) -> Responses {
        Responses {
            open: Vec::new(),
            next_id: 1,
            queue_frames,
            group_limit: None,
            dropped: 0,
            owner: None,
        }
    }

    /// Whether a fetch of the stream from `from` may be served: for a
    /// single device the first address to ask owns the URL (C118); a group
    /// serves each of its addresses (C103).
    pub fn claim(&mut self, from: IpAddr) -> bool {
        if self.group_limit.is_some() {
            return true;
        }
        *self.owner.get_or_insert(from) == from
    }

    /// Serves a group: one response per address, at most `limit` at once.
    pub fn set_group_limit(&mut self, limit: usize) {
        self.group_limit = Some(limit.clamp(1, MAX_GROUP_RESPONSES));
    }

    /// Opens a response for a `GET` from `from` and returns its id, and
    /// whether no other response is left open, so the pump starts again at
    /// the newest audio (C61).
    pub fn open(&mut self, from: IpAddr) -> (u64, bool) {
        match self.group_limit {
            None => self.open.clear(),
            Some(limit) => {
                self.open.retain(|response| response.from != from);
                while self.open.len() >= limit {
                    self.open.remove(0);
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let restart = self.open.is_empty();
        self.open.push(Response {
            id,
            from,
            queue: BlockQueue::new(self.queue_frames),
        });
        (id, restart)
    }

    pub fn close(&mut self, id: u64) {
        self.open.retain(|response| response.id != id);
    }

    pub fn pop(&mut self, id: u64) -> Popped {
        let primary = self.open.first().map(|response| response.id) == Some(id);
        let Some(response) = self.open.iter_mut().find(|response| response.id == id) else {
            return Popped::Ended;
        };
        match response.queue.pop() {
            Some(block) => Popped::Block { block, primary },
            None => Popped::Empty,
        }
    }

    /// Queues a block for every open response.
    pub fn push(&mut self, block: &[u8]) {
        for (index, response) in self.open.iter_mut().enumerate() {
            let before = response.queue.dropped();
            response.queue.push(block.to_vec());
            if index == 0 {
                self.dropped += response.queue.dropped() - before;
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// The addresses of the open responses, oldest first.
    pub fn addresses(&self) -> Vec<IpAddr> {
        self.open.iter().map(|response| response.from).collect()
    }

    /// Frames waiting for the oldest response.
    pub fn frames_queued(&self) -> usize {
        self.open
            .first()
            .map_or(0, |response| response.queue.frames())
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Connections served at once: the responses, a replacement and the
    /// artwork.
    fn connection_limit(&self) -> usize {
        self.group_limit
            .map_or(MAX_CONNECTIONS, |limit| MAX_CONNECTIONS.max(limit + 2))
    }
}

/// The state behind the lock that the pump and the responses share.
struct Live {
    responses: Responses,
    /// Set by a response that found none open: the pump starts again at the
    /// newest audio.
    restart: bool,
}

/// The stream's format and the path it is served under; the codec can
/// change once, for the fallback of C84.
struct Route {
    format: StreamFormat,
    path: String,
}

struct Shared {
    /// The pump's rate and block size, the same in every codec.
    pump_format: StreamFormat,
    route: Mutex<Route>,
    allowed: Mutex<Vec<IpAddr>>,
    /// A group's records, read on every request so a handover or a new
    /// member is answered at once (C97, C103).
    group: Mutex<Option<GroupRecords>>,
    artwork: Mutex<Option<Artwork>>,
    live: Mutex<Live>,
    wake: Condvar,
    stopped: AtomicBool,
    fetches: AtomicU64,
    frames_sent: AtomicU64,
    ring_dropped: AtomicU64,
    underrun_frames: AtomicU64,
    events: Mutex<VecDeque<ServerEvent>>,
    connections: Mutex<Vec<(TcpStream, JoinHandle<()>)>>,
    /// The thread, by name, a test makes panic as a bug in its work would.
    #[cfg(test)]
    panic_in: Mutex<Option<&'static str>>,
    /// Whether each thread that ran, by name, does so at audio priority.
    #[cfg(test)]
    raised: Mutex<BTreeMap<&'static str, bool>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    #[cfg(test)]
    fn test_panic(&self, thread: &'static str) {
        lock(&self.raised)
            .entry(thread)
            .or_insert_with(worker::raised);
        if *lock(&self.panic_in) == Some(thread) {
            panic!("a test panic in {thread}");
        }
    }

    fn report(&self, event: ServerEvent) {
        let mut events = lock(&self.events);
        if events.len() >= MAX_SERVER_EVENTS {
            events.pop_front();
        }
        events.push_back(event);
    }

    fn admits(&self, from: IpAddr) -> bool {
        // A static entry would outlive a handover until the next recover
        // (C97), so a group's records alone decide.
        match lock(&self.group).clone() {
            Some(records) => records.allowed().contains(&from),
            None => lock(&self.allowed).contains(&from),
        }
    }
}

/// What the stream server needs from the session.
#[derive(Clone, Debug)]
pub struct StreamConfig {
    /// The local address of the channel to the device (C55).
    pub local_ip: IpAddr,
    /// The address the channel to the device is connected to; nobody else
    /// gets an answer (C58, C115).
    pub allowed: Vec<IpAddr>,
    pub format: StreamFormat,
}

/// The running stream server of one session.
pub struct StreamServer {
    shared: Arc<Shared>,
    address: SocketAddr,
    token: String,
    accept: Option<JoinHandle<()>>,
    /// Ends only the current accept loop, for [`StreamServer::rebind`].
    accept_quit: Arc<AtomicBool>,
    pump: Option<JoinHandle<()>>,
}

impl fmt::Debug for StreamServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamServer")
            .field("address", &self.address)
            .finish()
    }
}

/// A random token of 128 bits as 32 hex digits (C9, C57).
pub fn random_token() -> Result<String, StreamError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| StreamError::Random)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `ip:port` as a URL authority (RFC 3986 §3.2.2, RFC 6874 for a zone).
fn authority(address: SocketAddr) -> String {
    match address {
        SocketAddr::V4(v4) => v4.to_string(),
        SocketAddr::V6(v6) if v6.scope_id() != 0 => {
            format!("[{}%25{}]:{}", v6.ip(), v6.scope_id(), v6.port())
        }
        SocketAddr::V6(v6) => format!("[{}]:{}", v6.ip(), v6.port()),
    }
}

impl StreamServer {
    /// Opens the listener on `config.local_ip` with a port the system picks
    /// (C56) and starts the pump on `reader`.
    pub fn start(config: StreamConfig, reader: AudioReader) -> Result<StreamServer, StreamError> {
        let token = random_token()?;
        let listener = TcpListener::bind((config.local_ip, 0)).map_err(StreamError::Bind)?;
        let address = listener.local_addr().map_err(StreamError::Bind)?;
        listener.set_nonblocking(true).map_err(StreamError::Bind)?;
        let format = config.format;
        let limit_frames = format.rate() as usize * QUEUE_LIMIT.as_millis() as usize / 1000;
        let shared = Arc::new(Shared {
            pump_format: format,
            route: Mutex::new(Route {
                format,
                path: format!("/{token}.{}", format.extension()),
            }),
            allowed: Mutex::new(config.allowed),
            group: Mutex::new(None),
            artwork: Mutex::new(None),
            live: Mutex::new(Live {
                responses: Responses::new(limit_frames),
                restart: false,
            }),
            wake: Condvar::new(),
            stopped: AtomicBool::new(false),
            fetches: AtomicU64::new(0),
            frames_sent: AtomicU64::new(0),
            ring_dropped: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            events: Mutex::new(VecDeque::new()),
            connections: Mutex::new(Vec::new()),
            #[cfg(test)]
            panic_in: Mutex::new(None),
            #[cfg(test)]
            raised: Mutex::new(BTreeMap::new()),
        });
        let accept_quit = Arc::new(AtomicBool::new(false));
        let accept = spawn_accept(listener, &shared, &accept_quit)?;
        let pump = {
            let shared = Arc::clone(&shared);
            let refused = Arc::clone(&shared);
            let failed = Arc::clone(&shared);
            // Without the pump no audio comes again: the server stops, so
            // the device sees its stream end instead of waiting on silence.
            worker::spawn_audio(
                "cast-pump",
                move || pump(reader, shared),
                move || refused.report(ServerEvent::PriorityRefused),
                move || {
                    failed.stopped.store(true, Ordering::SeqCst);
                    failed.wake.notify_all();
                },
            )
            .map_err(StreamError::Bind)?
        };
        Ok(StreamServer {
            shared,
            address,
            token,
            accept: Some(accept),
            accept_quit,
            pump: Some(pump),
        })
    }

    /// Moves the listener to `local_ip` under the same paths, for a channel
    /// that came back on another local address (C55). A response already
    /// open runs on.
    pub fn rebind(&mut self, local_ip: IpAddr) -> Result<(), StreamError> {
        if self.address.ip() == local_ip {
            return Ok(());
        }
        let listener = TcpListener::bind((local_ip, 0)).map_err(StreamError::Bind)?;
        let address = listener.local_addr().map_err(StreamError::Bind)?;
        listener.set_nonblocking(true).map_err(StreamError::Bind)?;
        let quit = Arc::new(AtomicBool::new(false));
        let accept = spawn_accept(listener, &self.shared, &quit)?;
        self.accept_quit.store(true, Ordering::SeqCst);
        if let Some(old) = self.accept.replace(accept) {
            let _ = old.join();
        }
        self.accept_quit = quit;
        self.address = address;
        Ok(())
    }

    /// The URL of the artwork being served, if any (C53).
    pub fn artwork_url(&self) -> Option<String> {
        let artwork = lock(&self.shared.artwork);
        let path = &artwork.as_ref()?.path;
        Some(format!("http://{}{path}", authority(self.address)))
    }

    /// The listener's address.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The session's random token (C57).
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The stream URL for `contentId` (C47, C55).
    pub fn url(&self) -> String {
        format!(
            "http://{}{}",
            authority(self.address),
            lock(&self.shared.route).path
        )
    }

    pub fn format(&self) -> StreamFormat {
        lock(&self.shared.route).format
    }

    /// Answers whatever `records` hold at the time of each request, a
    /// group's current addresses and its members' (C103), in place of the
    /// static list.
    pub fn follow_group(&self, records: GroupRecords) {
        *lock(&self.shared.group) = Some(records);
    }

    /// Answers only `peer`, the address a new channel connected to, and
    /// gives the URL to the next fetch from there when it moved (C115,
    /// C118).
    pub fn admit_only(&self, peer: IpAddr) {
        let mut allowed = lock(&self.shared.allowed);
        if *allowed != [peer] {
            *allowed = vec![peer];
            lock(&self.shared.live).responses.owner = None;
        }
    }

    /// Serves a group: one response per source address, at most `limit`
    /// at once (C103).
    pub fn set_group_limit(&self, limit: usize) {
        lock(&self.shared.live).responses.set_group_limit(limit);
    }

    /// Serves the stream in `codec` from now on, under the same token with
    /// that codec's extension, and returns the new URL (C84). The old URL
    /// gets 404; a response already open runs on until a new `GET`
    /// replaces it (C61).
    pub fn set_codec(&self, codec: Codec) -> String {
        {
            let mut route = lock(&self.shared.route);
            route.format = route.format.with_codec(codec);
            route.path = format!("/{}.{}", self.token, codec.name());
        }
        self.url()
    }

    /// Serves `bytes` as the track artwork under a new random path and
    /// returns its URL (C53). PNG and JPEG up to 1280 by 720 pixels.
    pub fn set_artwork(&self, bytes: Vec<u8>) -> Result<String, StreamError> {
        let (content_type, width, height) = image_size(&bytes).ok_or(StreamError::ArtworkFormat)?;
        if width > MAX_ARTWORK.0 || height > MAX_ARTWORK.1 {
            return Err(StreamError::ArtworkTooLarge { width, height });
        }
        let extension = if content_type == "image/png" {
            "png"
        } else {
            "jpg"
        };
        let path = format!("/{}.{extension}", random_token()?);
        let url = format!("http://{}{path}", authority(self.address));
        *lock(&self.shared.artwork) = Some(Artwork {
            path,
            content_type,
            bytes: Arc::new(bytes),
        });
        Ok(url)
    }

    pub fn stats(&self) -> StreamStats {
        let live = lock(&self.shared.live);
        let queue_frames_dropped = live.responses.dropped();
        StreamStats {
            fetches: self.shared.fetches.load(Ordering::Relaxed),
            frames_sent: self.shared.frames_sent.load(Ordering::Relaxed),
            frames_dropped: queue_frames_dropped + self.shared.ring_dropped.load(Ordering::Relaxed),
            queue_frames_dropped,
            frames_queued: live.responses.frames_queued() as u64,
            streaming: !live.responses.is_empty(),
            underrun_frames: self.shared.underrun_frames.load(Ordering::Relaxed),
        }
    }

    /// The pump ended on a fault (a bug) while the server ran: no audio
    /// comes again (C107).
    pub(crate) fn failed(&self) -> bool {
        self.pump.is_some() && self.shared.stopped.load(Ordering::SeqCst)
    }

    /// Makes the thread named `thread` panic at its next check.
    #[cfg(test)]
    pub(crate) fn panic_in(&self, thread: &'static str) {
        *lock(&self.shared.panic_in) = Some(thread);
    }

    pub fn poll_event(&self) -> Option<ServerEvent> {
        lock(&self.shared.events).pop_front()
    }

    /// Ends the stream response and closes the listener (C87); the token
    /// stops working (C57).
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// [`StreamServer::stop`] for an owner that keeps the server.
    pub fn stop_in_place(&mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
        let connections = std::mem::take(&mut *lock(&self.shared.connections));
        for (stream, _) in &connections {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        // A send blocked on a device that stopped reading may not return
        // when its socket is shut (WinSock); it ends within its write
        // timeout on its own, and the teardown does not wait for it.
        let until = Instant::now() + STOP_GRACE;
        for (_, thread) in connections {
            while !thread.is_finished() && Instant::now() < until {
                thread::sleep(Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

impl Drop for StreamServer {
    fn drop(&mut self) {
        if self.accept.is_some() || self.pump.is_some() {
            self.shutdown();
        }
    }
}

fn spawn_accept(
    listener: TcpListener,
    shared: &Arc<Shared>,
    quit: &Arc<AtomicBool>,
) -> Result<JoinHandle<()>, StreamError> {
    let shared = Arc::clone(shared);
    let failed = Arc::clone(&shared);
    let quit = Arc::clone(quit);
    worker::spawn(
        "cast-http",
        move || accept_loop(listener, shared, quit),
        move || {
            failed.report(ServerEvent::AcceptFailed(
                "the accept thread stopped".to_owned(),
            ))
        },
    )
    .map_err(StreamError::Bind)
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, quit: Arc<AtomicBool>) {
    let mut refused: VecDeque<(TcpStream, Instant)> = VecDeque::new();
    while !shared.stopped.load(Ordering::SeqCst) && !quit.load(Ordering::SeqCst) {
        #[cfg(test)]
        shared.test_panic("cast-http");
        drain_refused(&mut refused);
        match listener.accept() {
            Ok((stream, peer)) => {
                // Accepted sockets inherit the listener's non-blocking mode
                // on WinSock and BSD.
                let _ = stream.set_nonblocking(false);
                if !shared.admits(peer.ip()) {
                    shared.report(ServerEvent::Refused {
                        from: peer.ip(),
                        status: 403,
                    });
                    linger(&mut refused, refuse(stream, "403 Forbidden"));
                    continue;
                }
                let limit = lock(&shared.live).responses.connection_limit();
                let mut connections = lock(&shared.connections);
                connections.retain(|(_, thread)| !thread.is_finished());
                if connections.len() >= limit {
                    drop(connections);
                    shared.report(ServerEvent::Refused {
                        from: peer.ip(),
                        status: 503,
                    });
                    linger(&mut refused, refuse(stream, "503 Service Unavailable"));
                    continue;
                }
                drop(connections);
                let Ok(handle) = stream.try_clone() else {
                    continue;
                };
                let connection = Arc::clone(&shared);
                let failed = stream.try_clone();
                let spawned = worker::spawn_audio(
                    "cast-http-conn",
                    move || {
                        #[cfg(test)]
                        connection.test_panic("cast-http-conn");
                        let closer = stream.try_clone();
                        serve(stream, peer, connection);
                        // The clone kept for the teardown would hold the
                        // connection open after the response is done.
                        if let Ok(closer) = closer {
                            let _ = closer.shutdown(std::net::Shutdown::Both);
                        }
                    },
                    // The pump, refused as well, logged it.
                    || {},
                    // Closed, the device fetches again (C61).
                    move || {
                        if let Ok(failed) = failed {
                            let _ = failed.shutdown(std::net::Shutdown::Both);
                        }
                    },
                );
                if let Ok(thread) = spawned {
                    let mut connections = lock(&shared.connections);
                    connections.retain(|(_, thread)| !thread.is_finished());
                    connections.push((handle, thread));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                shared.report(ServerEvent::AcceptFailed(error.to_string()));
                thread::sleep(ACCEPT_POLL);
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    headers: FetchHeaders,
}

/// An error status from the accept thread, without a thread of its own.
/// The connection stays open for [`REFUSED_LINGER`] while the accept loop
/// reads what the client still sends: closing with unread data would reset
/// the connection, and a reset can discard the answer before the client
/// reads it.
fn refuse(mut stream: TcpStream, status: &str) -> Option<TcpStream> {
    stream.set_nonblocking(true).ok()?;
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write(response.as_bytes());
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Some(stream)
}

fn linger(refused: &mut VecDeque<(TcpStream, Instant)>, stream: Option<TcpStream>) {
    let Some(stream) = stream else {
        return;
    };
    if refused.len() >= MAX_REFUSED {
        refused.pop_front();
    }
    refused.push_back((stream, Instant::now() + REFUSED_LINGER));
}

/// Reads and discards what refused clients sent; closes each once the
/// client closed its side or its time is up.
fn drain_refused(refused: &mut VecDeque<(TcpStream, Instant)>) {
    let now = Instant::now();
    let mut buffer = [0u8; 1024];
    refused.retain_mut(|(stream, until)| {
        if now >= *until {
            return false;
        }
        for _ in 0..8 {
            match stream.read(&mut buffer) {
                Ok(0) => return false,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    });
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut data = Vec::new();
    let mut buffer = [0u8; 1024];
    let end = loop {
        if let Some(end) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if data.len() > MAX_REQUEST {
            return None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            return None;
        }
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return None,
            Ok(count) => data.extend_from_slice(&buffer[..count]),
        }
    };
    let text = String::from_utf8_lossy(&data[..end]);
    let mut lines = text.split("\r\n");
    let mut parts = lines.next()?.split(' ');
    let method = parts.next()?.to_owned();
    let target = parts.next()?;
    let path = target.split('?').next().unwrap_or(target).to_owned();
    Some(Request {
        method,
        path,
        headers: FetchHeaders::parse(lines),
    })
}

fn simple_response(stream: &mut TcpStream, status: &str, extra: &str) {
    let response =
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n{extra}Connection: close\r\n\r\n");
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn serve(mut stream: TcpStream, peer: SocketAddr, shared: Arc<Shared>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.set_nodelay(true);
    let from = peer.ip();
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    if !shared.admits(from) {
        shared.report(ServerEvent::Refused { from, status: 403 });
        return simple_response(&mut stream, "403 Forbidden", "");
    }
    let head = request.method == "HEAD";
    if !head && request.method != "GET" {
        shared.report(ServerEvent::Refused { from, status: 405 });
        return simple_response(
            &mut stream,
            "405 Method Not Allowed",
            "Allow: GET, HEAD\r\n",
        );
    }
    if shared.stopped.load(Ordering::SeqCst) {
        return simple_response(&mut stream, "404 Not Found", "");
    }
    let stream_format = {
        let route = lock(&shared.route);
        (request.path == route.path).then_some(route.format)
    };
    if let Some(format) = stream_format {
        if !lock(&shared.live).responses.claim(from) {
            shared.report(ServerEvent::Refused { from, status: 403 });
            return simple_response(&mut stream, "403 Forbidden", "");
        }
        let token = request.path.trim_start_matches('/');
        let token = token.split('.').next().unwrap_or_default();
        shared.report(ServerEvent::Fetch {
            from,
            head,
            headers: request.headers.for_log(token),
        });
        return serve_stream(stream, from, head, format, &shared);
    }
    let artwork = lock(&shared.artwork)
        .as_ref()
        .filter(|artwork| artwork.path == request.path)
        .map(|artwork| (artwork.content_type, Arc::clone(&artwork.bytes)));
    match artwork {
        Some((content_type, bytes)) => {
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
                bytes.len()
            );
            let _ = stream.write_all(headers.as_bytes());
            if !head {
                let _ = stream.write_all(&bytes);
            }
            let _ = stream.flush();
        }
        None => {
            shared.report(ServerEvent::Refused { from, status: 404 });
            simple_response(&mut stream, "404 Not Found", "");
        }
    }
}

/// Writes `data` as one chunk in a single write, built in `scratch`: on a
/// no-delay socket each write would leave as its own segment.
fn write_chunk(stream: &mut impl Write, scratch: &mut Vec<u8>, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    scratch.clear();
    write!(scratch, "{:X}\r\n", data.len())?;
    scratch.extend_from_slice(data);
    scratch.extend_from_slice(b"\r\n");
    stream.write_all(scratch)
}

fn serve_stream(
    mut stream: TcpStream,
    from: IpAddr,
    head: bool,
    format: StreamFormat,
    shared: &Shared,
) {
    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        format.content_type()
    );
    let bytes = format.rate() as usize * FRAME_BYTES * SEND_BUFFER.as_millis() as usize / 1000;
    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(bytes);
    if stream.write_all(headers.as_bytes()).is_err() || head {
        let _ = stream.flush();
        return;
    }
    shared.fetches.fetch_add(1, Ordering::Relaxed);
    let mine = {
        let mut live = lock(&shared.live);
        let (mine, restart) = live.responses.open(from);
        live.restart |= restart;
        mine
    };
    shared.wake.notify_all();
    let end = stream_body(&mut stream, mine, format, shared);
    lock(&shared.live).responses.close(mine);
    if end != ResponseEnd::ClosedByDevice {
        let _ = stream.write_all(b"0\r\n\r\n");
        let _ = stream.flush();
    }
    shared.report(ServerEvent::ResponseEnded(end));
}

fn stream_body(
    stream: &mut TcpStream,
    mine: u64,
    format: StreamFormat,
    shared: &Shared,
) -> ResponseEnd {
    let Ok(mut encoder) = format.encoder() else {
        return ResponseEnd::EncodeFailed;
    };
    let mut scratch = Vec::new();
    if write_chunk(stream, &mut scratch, &format.stream_header()).is_err() {
        return ResponseEnd::ClosedByDevice;
    }
    loop {
        let (block, primary) = {
            let mut live = lock(&shared.live);
            loop {
                if shared.stopped.load(Ordering::SeqCst) {
                    return ResponseEnd::Stopped;
                }
                match live.responses.pop(mine) {
                    Popped::Ended => return ResponseEnd::Replaced,
                    Popped::Block { block, primary } => break (block, primary),
                    Popped::Empty => {}
                }
                live = shared
                    .wake
                    .wait_timeout(live, Duration::from_millis(100))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        };
        let frames = (block.len() / FRAME_BYTES) as u64;
        let Ok(bytes) = encoder.encode(block) else {
            return ResponseEnd::EncodeFailed;
        };
        if write_chunk(stream, &mut scratch, &bytes)
            .and_then(|()| stream.flush())
            .is_err()
        {
            return ResponseEnd::ClosedByDevice;
        }
        if primary {
            shared.frames_sent.fetch_add(frames, Ordering::Relaxed);
        }
    }
}

/// What the pump sends next for a due 20 ms block.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum Pace {
    Audio,
    Silence,
    /// Nothing is due, or the ring is short within the underrun wait.
    Wait,
}

/// The pump's clock (C52, C64): which due blocks go out as audio and which
/// as silence, never ahead of real time.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Pacer {
    emitted: u64,
    // Once the ring has run dry, silence keeps the stream on the clock until
    // audio returns, so no debt goes out later as a burst.
    dry: bool,
    // How long the pump has watched the open debt, up to `last`. Debt that
    // outlasts the underrun wait while audio flows again is audio lost
    // upstream: silence pays it too.
    watched: Duration,
    last: Duration,
}

impl Pacer {
    /// The next block at `now`, the time since the stream's start, with
    /// `audio` saying whether the ring holds a whole block.
    pub fn next(&mut self, now: Duration, audio: bool) -> Pace {
        let due = (now.as_millis() / BLOCK.as_millis()) as u64;
        // Beyond the pump's longest sleep it ran late itself, and the audio of
        // that time waits in the ring: no underrun.
        self.watched += now.saturating_sub(self.last).min(BLOCK);
        self.last = now;
        if self.emitted >= due {
            self.watched = Duration::ZERO;
            return Pace::Wait;
        }
        let pace = if audio {
            self.dry = false;
            Pace::Audio
        } else if self.dry || self.watched > UNDERRUN {
            self.dry = true;
            Pace::Silence
        } else {
            return Pace::Wait;
        };
        self.emitted += 1;
        pace
    }

    /// Blocks sent so far.
    pub fn emitted(&self) -> u64 {
        self.emitted
    }
}

/// A sample at most this far from zero is silence: about -90 dBFS.
const SILENT_SAMPLE: i16 = 1;

/// Silence that lasts this long is logged, so a quiet passage is not.
const SILENCE_LOGGED: Duration = Duration::from_secs(1);

/// Watches the blocks the pump sends for a lasting silence, for the log
/// only: the blocks go out as they are.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct SilenceWatch {
    silent_frames: u64,
    logged: bool,
}

impl SilenceWatch {
    /// One block of `frames` frames at `rate`; the event to log, if any.
    pub fn block(&mut self, silent: bool, frames: u64, rate: u32) -> Option<ServerEvent> {
        let ms = |frames: u64| frames * 1000 / u64::from(rate);
        if !silent {
            let silent_frames = std::mem::take(&mut self.silent_frames);
            return std::mem::take(&mut self.logged).then(|| ServerEvent::InputSound {
                silent_ms: ms(silent_frames),
            });
        }
        self.silent_frames += frames;
        let held = ms(self.silent_frames);
        if self.logged || held < SILENCE_LOGGED.as_millis() as u64 {
            return None;
        }
        self.logged = true;
        Some(ServerEvent::InputSilent { held_ms: held })
    }
}

/// Whether every 16-bit sample of `block` is silence.
#[doc(hidden)]
pub fn is_silent(block: &[u8]) -> bool {
    block
        .as_chunks::<2>()
        .0
        .iter()
        .all(|pair| i16::from_le_bytes(*pair).unsigned_abs() <= SILENT_SAMPLE.unsigned_abs())
}

/// What one round of the pump took from the ring.
struct Round {
    blocks: Vec<Vec<u8>>,
    /// Frames of silence among the blocks.
    silent: u64,
    /// Frames of a backlog it skipped.
    dropped: u64,
}

/// One round of the pump: the blocks due on `clock`, the time since the
/// stream's start, and a ring past [`RING_BACKLOG`] skipped to its newest.
fn round(
    pacer: &mut Pacer,
    reader: &mut AudioReader,
    format: StreamFormat,
    mut clock: impl FnMut() -> Duration,
) -> Round {
    let block_frames = format.block_frames();
    let backlog_frames = format.rate() as usize * RING_BACKLOG.as_millis() as usize / 1000;
    let mut round = Round {
        blocks: Vec::new(),
        silent: 0,
        dropped: 0,
    };
    let now = clock();
    loop {
        match pacer.next(now, reader.available() >= block_frames) {
            Pace::Audio => {
                let mut block = Vec::with_capacity(block_frames * FRAME_BYTES);
                reader.read_into(&mut block, block_frames);
                round.blocks.push(block);
            }
            Pace::Silence => {
                round.blocks.push(vec![0; block_frames * FRAME_BYTES]);
                round.silent += block_frames as u64;
            }
            Pace::Wait => break,
        }
    }
    let available = reader.available();
    // What fell due while the pump was held since is late audio, no backlog.
    let due = (clock().as_millis() / BLOCK.as_millis()) as u64;
    let owed = due.saturating_sub(pacer.emitted()) as usize * block_frames;
    if available > backlog_frames + owed {
        round.dropped = reader.skip_to_newest(owed + block_frames) as u64;
    }
    round
}

/// Moves 20 ms blocks from the ring to the queue, never ahead of real time
/// (C64). Without a response the ring is drained, so a new response starts
/// at the newest audio (C61).
fn pump(mut reader: AudioReader, shared: Arc<Shared>) {
    let format = shared.pump_format;
    let queue_blocks = (QUEUE_LIMIT.as_millis() / BLOCK.as_millis()) as u64;
    let mut start = Instant::now();
    let mut pacer = Pacer::default();
    let mut overflow = reader.overflow();
    let mut silence = SilenceWatch::default();
    while !shared.stopped.load(Ordering::SeqCst) {
        #[cfg(test)]
        shared.test_panic("cast-pump");
        // Frames the full ring refused never reach a block: dropped too (C79).
        let refused = reader.overflow();
        shared
            .ring_dropped
            .fetch_add(refused - overflow, Ordering::Relaxed);
        overflow = refused;
        let streaming = {
            let mut live = lock(&shared.live);
            if live.restart {
                live.restart = false;
                start = Instant::now();
                pacer = Pacer::default();
                reader.skip_to_newest(0);
            }
            !live.responses.is_empty()
        };
        if !streaming {
            reader.skip_to_newest(0);
            thread::sleep(BLOCK);
            continue;
        }
        let now = start.elapsed();
        if (now.as_millis() / BLOCK.as_millis()) as u64 - pacer.emitted() > queue_blocks {
            // After a stall longer than the queue (a sleeping computer), the
            // missed time is gone; silence for all of it would only be
            // dropped again.
            start = Instant::now();
            pacer = Pacer::default();
        }
        let Round {
            blocks,
            silent,
            dropped,
        } = round(&mut pacer, &mut reader, format, || start.elapsed());
        for block in &blocks {
            let frames = format.block_frames() as u64;
            if let Some(event) = silence.block(is_silent(block), frames, format.rate()) {
                shared.report(event);
            }
        }
        shared.ring_dropped.fetch_add(dropped, Ordering::Relaxed);
        if !blocks.is_empty() {
            let mut live = lock(&shared.live);
            if !live.restart {
                for block in &blocks {
                    live.responses.push(block);
                }
            }
            // Under the lock stats() reads, so no snapshot counts silence a push is still to queue.
            shared.underrun_frames.fetch_add(silent, Ordering::Relaxed);
            drop(live);
            shared.wake.notify_all();
        }
        let next = start + BLOCK * (pacer.emitted() as u32 + 1);
        thread::sleep(
            next.saturating_duration_since(Instant::now())
                .min(BLOCK)
                .max(Duration::from_millis(2)),
        );
    }
}

/// The content type and pixel size of a PNG or JPEG image.
pub fn image_size(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.starts_with(PNG) {
        if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
            return None;
        }
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return Some(("image/png", width, height));
    }
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        if marker == 0xFF {
            at += 1;
            continue;
        }
        let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        let is_frame = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_frame {
            let segment = bytes.get(at + 4..at + 9)?;
            let height = u16::from_be_bytes([segment[1], segment[2]]) as u32;
            let width = u16::from_be_bytes([segment[3], segment[4]]) as u32;
            return Some(("image/jpeg", width, height));
        }
        if length < 2 {
            return None;
        }
        at += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records each write it is handed.
    #[derive(Default)]
    struct Writes(Vec<Vec<u8>>);

    impl Write for Writes {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.push(buf.to_vec());
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn loopback_server() -> StreamServer {
        let (_writer, reader) = crate::audio::audio_ring(48_000);
        let loopback = IpAddr::from([127, 0, 0, 1]);
        let config = StreamConfig {
            local_ip: loopback,
            allowed: vec![loopback],
            format: StreamFormat::wav(48_000).expect("rate"),
        };
        StreamServer::start(config, reader).expect("server")
    }

    /// What becomes of the capture's audio while the pump is held.
    #[derive(Clone, Copy, PartialEq)]
    enum Capture {
        OnTime,
        /// Held as well: it all comes in one write, 4 ms after the pump woke.
        Late,
        Lost,
    }

    struct Played {
        captured: u32,
        /// The numbers of the frames the ring took, and of those sent.
        taken: Vec<u32>,
        heard: Vec<u32>,
        silent: u64,
        dropped: u64,
        /// The most blocks owed, and frames left in the ring, after a round
        /// from 300 ms past the hold on.
        owed: u64,
        waiting: usize,
    }

    /// Frame `n` of the test audio carries its number, and is never silent.
    fn samples(frames: &[u32]) -> Vec<i16> {
        let numbered = |n: &u32| [(n % 30_000) as i16 + 2, (n / 30_000) as i16 + 2];
        frames.iter().flat_map(numbered).collect()
    }

    fn numbers(block: &[u8]) -> impl Iterator<Item = u32> {
        let sample = |bytes: [u8; 2]| u32::from(u16::from_le_bytes(bytes));
        block
            .as_chunks::<FRAME_BYTES>()
            .0
            .iter()
            .map(move |&[a, b, c, d]| (sample([a, b]), sample([c, d])))
            .filter(|frame| *frame != (0, 0))
            .map(|(low, high)| (high - 2) * 30_000 + low - 2)
    }

    /// Six seconds on a test clock: every 10 ms the capture hands a ring of
    /// `ring` frames the last 10 ms, 6 ms late, and the pump is held for the
    /// `held` ms before 3 s.
    fn play_with_the_pump_held(ring: usize, held: u64, capture: Capture) -> Played {
        let format = StreamFormat::wav(48_000).expect("rate");
        let (writer, mut reader) = crate::audio::audio_ring(ring);
        let mut pacer = Pacer::default();
        let hold = 3_000 - held..3_000;
        let (mut wake, mut pending) = (0, Vec::new());
        let mut played = Played {
            captured: 0,
            taken: Vec::new(),
            heard: Vec::new(),
            silent: 0,
            dropped: 0,
            owed: 0,
            waiting: 0,
        };
        for t in 0..6_000 {
            if t % 10 == 6 && t > 6 {
                if capture != Capture::Lost || !hold.contains(&t) {
                    pending.extend(played.captured..played.captured + 480);
                }
                played.captured += 480;
            }
            if capture != Capture::Late || !(hold.start..3_004).contains(&t) {
                let count = writer.write_i16(&samples(&pending));
                played.taken.extend(&pending[..count]);
                pending.clear();
            }
            if t < wake || hold.contains(&t) {
                continue;
            }
            let round = round(&mut pacer, &mut reader, format, || Duration::from_millis(t));
            for block in &round.blocks {
                played.heard.extend(numbers(block));
            }
            played.silent += round.silent;
            played.dropped += round.dropped;
            if t >= 3_300 {
                played.owed = played.owed.max(t / 20 - pacer.emitted());
                played.waiting = played.waiting.max(reader.available());
            }
            // As the pump sleeps.
            wake = (20 * (pacer.emitted() + 1)).min(t + 20).max(t + 2);
        }
        played
    }

    /// Every frame the ring took was sent, in order, and the stream is back
    /// on the clock; `waiting` frames may be left in the ring.
    fn assert_all_heard(played: &Played, waiting: usize, what: &str) {
        let count = played.heard.len();
        assert_eq!(played.dropped, 0, "{what}: frames dropped");
        assert!(
            played.heard == played.taken[..count.min(played.taken.len())],
            "{what}: heard other frames than the ring took"
        );
        let left = played.taken.len() - count;
        assert!(left <= waiting, "{what}: {left} frames never sent");
        assert!(played.owed <= 1, "{what}: {} blocks behind", played.owed);
        assert!(
            played.waiting <= waiting,
            "{what}: {} frames wait in the ring",
            played.waiting
        );
    }

    const HELD: [u64; 3] = [150, 400, 1_200];
    /// The ring on Windows and Linux; the Mac's holds half of it.
    const RING: usize = 96_000;

    // covers: C52, C64
    #[test]
    fn a_pump_held_while_the_capture_ran_on_sends_what_the_ring_holds_without_silence() {
        for held in HELD {
            let played = play_with_the_pump_held(RING, held, Capture::OnTime);
            let what = format!("held {held} ms");
            assert_all_heard(&played, 960, &what);
            assert_eq!(played.silent, 0, "{what}: silence for audio in the ring");
        }
    }

    // covers: C52, C64
    #[test]
    fn a_pump_and_a_capture_held_together_play_on_with_every_frame() {
        for held in HELD {
            let played = play_with_the_pump_held(RING, held, Capture::Late);
            let what = format!("held {held} ms");
            assert_all_heard(&played, 960, &what);
            assert_eq!(played.silent, 0, "{what}: silence for audio 4 ms late");
        }
    }

    // covers: C52, C64
    #[test]
    fn a_hold_longer_than_the_ring_pays_only_the_audio_it_refused() {
        for capture in [Capture::OnTime, Capture::Late] {
            let played = play_with_the_pump_held(RING / 2, 1_200, capture);
            assert_all_heard(&played, 1_920, "a ring of 1 s");
            let refused = u64::from(played.captured) - played.taken.len() as u64;
            assert!(refused >= 9_000, "{refused}");
            assert!(
                played.silent.abs_diff(refused) <= 960,
                "{} frames of silence for {refused} refused",
                played.silent
            );
        }
    }

    // covers: C52, C64
    #[test]
    fn audio_lost_while_the_pump_was_held_is_paid_with_silence() {
        for held in HELD {
            let played = play_with_the_pump_held(RING, held, Capture::Lost);
            let what = format!("held {held} ms");
            assert_all_heard(&played, 1_920, &what);
            assert!(
                played.silent.abs_diff(48 * held) <= 960,
                "{what}: {} frames of silence",
                played.silent
            );
        }
    }

    // covers: C52, C64
    #[test]
    fn a_pump_held_after_it_read_its_clock_takes_the_late_audio_for_no_backlog() {
        let format = StreamFormat::wav(48_000).expect("rate");
        let (writer, mut reader) = crate::audio::audio_ring(RING);
        let mut pacer = Pacer::default();
        let frames: Vec<u32> = (0..420 * 48).collect();
        let mut time = Duration::from_millis(20);
        let first = round(&mut pacer, &mut reader, format, || {
            let now = time;
            if now < Duration::from_millis(420) {
                writer.write_i16(&samples(&frames));
                time = Duration::from_millis(420);
            }
            now
        });
        let second = round(&mut pacer, &mut reader, format, || {
            Duration::from_millis(420)
        });
        assert_eq!(first.dropped + second.dropped, 0, "late audio dropped");
        let blocks = first.blocks.iter().chain(&second.blocks);
        let heard: Vec<u32> = blocks.flat_map(|block| numbers(block)).collect();
        assert!(heard == frames, "{} of {} frames", heard.len(), 420 * 48);
    }

    /// A server a device connected to, once each of its threads ran.
    fn server_with_a_connection() -> (StreamServer, TcpStream) {
        #[cfg(not(any(windows, target_os = "macos")))]
        worker::raise_threads_with(|| worker::ASKED.set(true));
        let server = loopback_server();
        let client = TcpStream::connect(server.address()).expect("connect");
        let until = Instant::now() + Duration::from_secs(5);
        while lock(&server.shared.raised).len() < 3 && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        (server, client)
    }

    // covers: C144
    #[test]
    fn the_two_threads_a_stream_waits_on_run_at_audio_priority() {
        let (server, _client) = server_with_a_connection();
        let threads = [
            ("cast-http", false),
            ("cast-http-conn", true),
            ("cast-pump", true),
        ];
        assert_eq!(*lock(&server.shared.raised), BTreeMap::from(threads));
        assert_eq!(server.poll_event(), None);
    }

    // covers: C144
    #[test]
    fn a_refused_priority_is_logged_once_and_the_stream_runs_at_normal_priority() {
        worker::REFUSE.set(true);
        let (server, _client) = server_with_a_connection();
        let threads = ["cast-http", "cast-http-conn", "cast-pump"].map(|name| (name, false));
        assert_eq!(*lock(&server.shared.raised), BTreeMap::from(threads));
        assert_eq!(server.poll_event(), Some(ServerEvent::PriorityRefused));
        assert_eq!(server.poll_event(), None);
    }

    // A panic in the accept thread (a bug) is reported as the listener
    // failing, so the session hears of it.
    // covers: C107
    #[test]
    fn a_panic_in_the_accept_thread_reports_the_listener_failed() {
        let server = loopback_server();
        server.panic_in("cast-http");
        let until = Instant::now() + Duration::from_secs(5);
        let mut event = server.poll_event();
        while event.is_none() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
            event = server.poll_event();
        }
        assert!(
            matches!(event, Some(ServerEvent::AcceptFailed(_))),
            "{event:?}"
        );
    }

    // A panic in a connection's thread (a bug) closes that connection at
    // once, so the device fetches again instead of waiting on it (C61).
    // covers: C107
    #[test]
    fn a_panic_in_a_connection_thread_closes_the_connection() {
        let server = loopback_server();
        server.panic_in("cast-http-conn");
        let mut client = TcpStream::connect(server.address()).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        let mut answer = Vec::new();
        match client.read_to_end(&mut answer) {
            Ok(_) => assert!(answer.is_empty(), "{answer:?}"),
            Err(error) => assert!(
                !matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ),
                "still open: {error:?}"
            ),
        }
    }

    #[test]
    fn a_group_limit_from_a_huge_member_count_is_clamped() {
        let mut responses = Responses::new(1024);
        responses.set_group_limit(10_001);
        assert_eq!(responses.group_limit, Some(MAX_GROUP_RESPONSES));
        assert_eq!(responses.connection_limit(), MAX_GROUP_RESPONSES + 2);
    }

    #[test]
    fn a_chunk_leaves_in_one_write() {
        let mut writes = Writes::default();
        let mut scratch = Vec::new();
        write_chunk(&mut writes, &mut scratch, &[7; 26]).unwrap();
        write_chunk(&mut writes, &mut scratch, &[]).unwrap();
        let mut expected = b"1A\r\n".to_vec();
        expected.extend_from_slice(&[7; 26]);
        expected.extend_from_slice(b"\r\n");
        assert_eq!(writes.0, [expected]);
    }
}
