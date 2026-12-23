//! The system's media sessions, read on one thread for both the receivers'
//! track info ([`MediaSessionReader`]) and the Now Playing card
//! ([`MediaCardReader`]). What lists and drives the sessions is a
//! [`SessionList`]: Windows' system media transport controls
//! (`wasapi::read_media_sessions`) or the MPRIS players on Linux
//! (`mpris::read_media_sessions`).
//!
//! The thread sleeps while neither follows a source, then reads every
//! [`POLL_INTERVAL`](crate::audio::now_playing::POLL_INTERVAL): it lists the sessions once, picks the one that counts
//! for each reader ([`SessionList::pick`]) and reads a picked session's
//! thumbnail once. Every wait on an app is bounded by [`APP_WAIT`], and a
//! thumbnail that missed it isn't asked for again for [`MISS_RETRY`]. The
//! receivers' reading goes out before any work only the card needs. Artwork
//! is made from the thumbnail's bytes once per track, and the receivers'
//! track carries its session's timeline. A card button goes to the session
//! that counts when the thread takes it, and the sessions are read again
//! [`AFTER_COMMAND`] later, so the card shows the new state without waiting
//! for the next poll. A change the system reports ([`SessionList::watch`])
//! has them read at once, at most once per [`CHANGE_GAP`]. Nothing else
//! waits on the thread: the readers meet it only under a lock held for a
//! copy. Errors are logged once until reading works again, and count as no
//! track.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::audio::now_playing::{
    DROP_AFTER, FittedArtwork, Follow, MediaSession, RawTimeline, Reading, Timeline, Track,
    TrackReader, app_label, pick, wall_ticks,
};
use crate::debug_log::DebugLog;
use crate::now_playing_card::{
    ART_HOLD, ArtworkCache, CardArtwork, CardSource, CardTrack, MediaControls, Transport,
};

/// How soon the sessions are read again after a button: long enough for
/// most apps to have changed their state.
const AFTER_COMMAND: Duration = Duration::from_millis(400);

/// The least time between two readings a change the system reported
/// asked for, so an app that reports changes in a stream doesn't keep the
/// thread reading.
const CHANGE_GAP: Duration = Duration::from_millis(300);

/// How long a listing waits on apps for their sessions' properties, a
/// reading for a thumbnail, and a button for the app to take it. Past it the
/// session is left out of that listing, or its track shows without artwork.
pub const APP_WAIT: Duration = Duration::from_secs(1);

/// How long a track's thumbnail that couldn't be read in time isn't asked
/// for again.
const MISS_RETRY: Duration = Duration::from_secs(30);

/// The largest thumbnail read; an app's is a few hundred kilobytes at most.
pub const THUMBNAIL_LIMIT: u64 = 16 << 20;

/// Artwork kept for at most this many tracks.
const ARTWORK_CACHE: usize = 32;

/// Where the thread reads sessions from, and how it makes their artwork:
/// the system's, or a fake in the tests. Errors are text for the log.
pub trait SessionList {
    type Session;

    /// Every session listed now, described. One app's session that fails to
    /// answer within [`APP_WAIT`] is left out.
    fn list(&mut self) -> Result<Vec<(MediaSession, Self::Session)>, String>;

    /// The listed session whose track counts for `follow`. A system that
    /// tells an app's sessions apart better than by their app IDs replaces
    /// this.
    fn pick(&self, listed: &[(MediaSession, Self::Session)], follow: &Follow) -> Option<usize> {
        let described: Vec<MediaSession> =
            listed.iter().map(|(session, _)| session.clone()).collect();
        pick(&described, follow)
    }

    /// The session's thumbnail as an encoded image, read by `deadline`;
    /// `None` while it has none.
    fn thumbnail(
        &self,
        session: &Self::Session,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>, String>;

    /// The session's timeline as it reports it now.
    fn timeline(&self, session: &Self::Session) -> Result<RawTimeline, String>;

    /// Shuffle and repeat as the session reports them now.
    fn modes(&self, _session: &Self::Session) -> crate::now_playing_card::PlayModes {
        crate::now_playing_card::PlayModes::default()
    }

    /// Sends `command` to the session and waits for the app until
    /// `deadline`: whether it took it.
    fn send(
        &self,
        session: &Self::Session,
        command: Transport,
        deadline: Instant,
    ) -> Result<bool, String>;

    /// Forgets what a failed listing may have left broken.
    fn reset(&mut self);

    /// An encoded image as fitted receiver artwork
    /// ([`crate::audio::now_playing::fit_artwork`]); `None` when not even
    /// the smallest size fits.
    fn fit_image(&self, image: &[u8]) -> Result<Option<FittedArtwork>, String>;

    /// An encoded image as the card's tile; `None` for an empty image.
    fn card_artwork(&self, image: &[u8]) -> Result<Option<CardArtwork>, String>;

    /// An encoded image's own pixel size, before any scaling of ours.
    fn image_size(&self, image: &[u8]) -> Result<(u32, u32), String>;

    /// AudioSync's icon fitted as receiver artwork; `None`, logged, when it
    /// can't be.
    fn icon(&self, log: &DebugLog) -> Option<FittedArtwork>;

    /// Has `changed` told whenever the system reports a session changed, so
    /// the thread reads the sessions then rather than at the next poll. A
    /// system that reports nothing keeps this and is only polled.
    fn watch(&mut self, _changed: Changed) {}
}

/// Wakes the reading thread to read the sessions now; any thread may call
/// it, and after the thread has ended it does nothing.
#[derive(Clone)]
pub struct Changed(Weak<Shared>);

impl Changed {
    pub fn notify(&self) {
        if let Some(shared) = self.0.upgrade() {
            shared.lock().changed = true;
            shared.wake.notify_all();
        }
    }
}

#[derive(Default)]
struct State {
    track: Option<Follow>,
    /// Counts follow changes, so a reading made for an earlier one is
    /// dropped.
    track_generation: u64,
    track_reading: Option<Reading>,
    /// The app that played last, as track info tells it.
    track_played_last: Option<String>,
    icon: Option<FittedArtwork>,
    card: Option<CardSource>,
    card_generation: u64,
    card_reading: Option<Option<CardTrack>>,
    /// Told whenever a card reading is ready.
    card_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    commands: Vec<Transport>,
    /// Controls a speaker's remote asked for, sent to the session that
    /// counts for `track`.
    remote: Vec<Transport>,
    /// The readers not dropped yet.
    readers: u8,
    /// The system reported a change since the sessions were last read.
    changed: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The receivers' track info, read on the shared thread.
pub struct MediaSessionReader {
    shared: Arc<Shared>,
}

impl TrackReader for MediaSessionReader {
    fn follow(&mut self, follow: Option<Follow>) {
        let mut state = self.shared.lock();
        if state.track != follow {
            state.track = follow;
            state.track_generation += 1;
            state.track_reading = None;
            state.track_played_last = None;
            state.remote.clear();
            self.shared.wake.notify_all();
        }
    }

    fn take_reading(&mut self) -> Option<Reading> {
        self.shared.lock().track_reading.take()
    }

    fn icon(&mut self) -> Option<FittedArtwork> {
        self.shared.lock().icon.clone()
    }

    fn send(&mut self, command: Transport) {
        let mut state = self.shared.lock();
        if state.track.is_some() {
            state.remote.push(command);
            self.shared.wake.notify_all();
        }
    }

    fn played_last(&mut self, app_id: Option<&str>) {
        self.shared.lock().track_played_last = app_id.map(str::to_owned);
    }
}

impl Drop for MediaSessionReader {
    // Not joined: the thread may be waiting on an app's session.
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.track = None;
        state.track_generation += 1;
        state.readers -= 1;
        self.shared.wake.notify_all();
    }
}

/// The Now Playing card's sessions, read and driven on the shared thread.
pub struct MediaCardReader {
    shared: Arc<Shared>,
}

impl MediaControls for MediaCardReader {
    fn follow(&mut self, source: Option<CardSource>) {
        let mut state = self.shared.lock();
        if state.card != source {
            state.card = source;
            state.card_generation += 1;
            state.card_reading = None;
            state.commands.clear();
            self.shared.wake.notify_all();
        }
    }

    fn take_reading(&mut self) -> Option<Option<CardTrack>> {
        self.shared.lock().card_reading.take()
    }

    fn on_reading(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.shared.lock().card_wake = Some(wake);
    }

    fn send(&mut self, command: Transport) {
        self.shared.lock().commands.push(command);
        self.shared.wake.notify_all();
    }
}

impl Drop for MediaCardReader {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.card = None;
        state.card_generation += 1;
        state.commands.clear();
        state.readers -= 1;
        self.shared.wake.notify_all();
    }
}

/// Starts the thread that reads the sessions `make` opens on it, for both
/// readers. It reads nothing until one follows a source and ends once both
/// are dropped. A thread that can't start, or whose sessions can't be
/// opened, is logged, and neither reader ever reads.
pub fn spawn<L, M>(make: M, poll: Duration, log: DebugLog) -> (MediaSessionReader, MediaCardReader)
where
    L: SessionList,
    M: FnOnce() -> Result<L, String> + Send + 'static,
{
    let shared = Arc::new(Shared::default());
    shared.lock().readers = 2;
    let thread_shared = shared.clone();
    let thread_log = log.clone();
    let spawned = thread::Builder::new()
        .name("audiosync-now-playing".to_owned())
        .spawn(move || run(&thread_shared, make, poll, &thread_log));
    if let Err(error) = spawned {
        log.log(|| format!("now playing: the reading thread couldn't start: {error}"));
    }
    (
        MediaSessionReader {
            shared: shared.clone(),
        },
        MediaCardReader { shared },
    )
}

fn run<L: SessionList>(
    shared: &Arc<Shared>,
    make: impl FnOnce() -> Result<L, String>,
    poll: Duration,
    log: &DebugLog,
) {
    let mut sessions = match make() {
        Ok(sessions) => sessions,
        Err(error) => {
            log.log(|| format!("now playing: {error}"));
            return;
        }
    };
    sessions.watch(Changed(Arc::downgrade(shared)));
    shared.lock().icon = sessions.icon(log);
    let mut reader = Reader::new(sessions);
    let mut card_seen = 0;
    loop {
        let woken_by_change;
        let (track, track_generation, played_last, card, card_generation, commands, remote) = {
            let mut state = shared
                .wake
                .wait_while(shared.lock(), |state| {
                    state.track.is_none() && state.card.is_none() && state.readers > 0
                })
                .unwrap_or_else(PoisonError::into_inner);
            if state.readers == 0 {
                return;
            }
            woken_by_change = std::mem::take(&mut state.changed);
            let commands = std::mem::take(&mut state.commands);
            let remote = std::mem::take(&mut state.remote);
            (
                state.track.clone(),
                state.track_generation,
                state.track_played_last.clone(),
                state.card.clone().map(follow_for),
                state.card_generation,
                commands,
                remote,
            )
        };
        if card_generation != card_seen {
            card_seen = card_generation;
            reader.card_played_last = None;
        }
        // The host logged the command already (S279), so the send stays quiet.
        if let Some(track) = &track {
            for command in &remote {
                reader.send(
                    track,
                    played_last.as_deref(),
                    *command,
                    &DebugLog::default(),
                );
            }
        }
        if let Some(card) = &card {
            let played_last = reader.card_played_last.clone();
            for command in &commands {
                reader.send(card, played_last.as_deref(), *command, log);
            }
        }
        let mut listing = reader.listing(log);
        // The receivers' reading goes out first, so a thumbnail only the
        // card needs never holds it back.
        if let Some(follow) = &track {
            let track = reader.track(&mut listing, follow, played_last.as_deref(), log);
            let mut state = shared.lock();
            if state.track_generation == track_generation {
                state.track_reading = Some(Reading { track });
            }
        }
        if let Some(follow) = &card {
            let card = reader.card(&mut listing, follow, log);
            let wake = {
                let mut state = shared.lock();
                if state.card_generation == card_generation {
                    state.card_reading = Some(card);
                    state.card_wake.clone()
                } else {
                    None
                }
            };
            if let Some(wake) = wake {
                wake();
            }
        }
        let state = shared.lock();
        let sent =
            (card.is_some() && !commands.is_empty()) || (track.is_some() && !remote.is_empty());
        let wait = if sent { AFTER_COMMAND } else { poll };
        let quiet = move |state: &mut State| {
            state.track_generation == track_generation
                && state.card_generation == card_generation
                && state.commands.is_empty()
                && state.remote.is_empty()
                && state.readers > 0
        };
        let gap = if woken_by_change {
            wait.min(CHANGE_GAP)
        } else {
            Duration::ZERO
        };
        let (state, _) = shared
            .wake
            .wait_timeout_while(state, gap, quiet)
            .unwrap_or_else(PoisonError::into_inner);
        let _ = shared
            .wake
            .wait_timeout_while(state, wait - gap, |state| quiet(state) && !state.changed)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn follow_for(source: CardSource) -> Follow {
    match source {
        CardSource::AnyApp => Follow::AnyApp,
        CardSource::App { executable, pid } => Follow::App { executable, pid },
        CardSource::Mix {
            executables,
            except,
        } => Follow::Mix {
            executables,
            except,
        },
    }
}

/// The reading thread's own state.
struct Reader<L> {
    sessions: L,
    /// Receiver artwork by track; `None` for a thumbnail that couldn't be
    /// fitted.
    jpegs: HashMap<String, Option<FittedArtwork>>,
    /// Card artwork by track.
    tiles: ArtworkCache,
    /// When each track's thumbnail last failed to be read in time. It is
    /// not asked again for [`MISS_RETRY`], so an app that hangs costs the
    /// thread one wait per track, not one per poll.
    misses: HashMap<String, Instant>,
    /// The last track logged as having no thumbnail, so it is said once.
    uncovered: Option<String>,
    /// The hash of each track's thumbnail as read.
    covers: HashMap<String, u64>,
    /// By app: the album (the track's key when it has none, as a browser
    /// video) and cover hash of the track shown last.
    last_cover: HashMap<String, (String, u64)>,
    /// A track whose thumbnail is still another album's, and since when.
    /// Its cover isn't kept, so it is read again until it changes.
    stale: Option<(String, Instant)>,
    /// The last listing failed, and said so.
    failing: bool,
    /// The last tracks read, for the log.
    last_track: Option<MediaSession>,
    last_card: Option<MediaSession>,
    /// The app the card last showed playing, kept until it has given no
    /// track for [`DROP_AFTER`] (S218), counted from `card_idle_since`.
    card_played_last: Option<String>,
    card_idle_since: Option<Instant>,
}

/// One listing of the sessions, which both readers' readings come from.
struct Listing<S> {
    listed: Vec<(MediaSession, S)>,
    /// Thumbnails read for this listing, by session index.
    thumbnails: Vec<(usize, Option<Vec<u8>>)>,
}

impl<L: SessionList> Reader<L> {
    fn new(sessions: L) -> Reader<L> {
        Reader {
            sessions,
            jpegs: HashMap::new(),
            tiles: ArtworkCache::default(),
            misses: HashMap::new(),
            uncovered: None,
            covers: HashMap::new(),
            last_cover: HashMap::new(),
            stale: None,
            failing: false,
            last_track: None,
            last_card: None,
            card_played_last: None,
            card_idle_since: None,
        }
    }

    /// The sessions listed now; none when listing fails.
    fn listing(&mut self, log: &DebugLog) -> Listing<L::Session> {
        Listing {
            listed: self.listed(log),
            thumbnails: Vec::new(),
        }
    }

    /// The receivers' track for `follow`, or `None` when no session counts.
    fn track(
        &mut self,
        listing: &mut Listing<L::Session>,
        follow: &Follow,
        played_last: Option<&str>,
        log: &DebugLog,
    ) -> Option<Track> {
        let index = self.counting(&listing.listed, follow, played_last);
        self.log_track(index.map(|index| &listing.listed[index].0), log);
        let index = index?;
        let session = listing.listed[index].0.clone();
        // Read at each poll rather than on a change notice, which needs a
        // handler on every session as they come and go: track info passes
        // on only a jump, so a poll that finds none sends nothing.
        let timeline = self
            .sessions
            .timeline(&listing.listed[index].1)
            .ok()
            .and_then(|raw| Timeline::read(raw, wall_ticks(SystemTime::now()), Instant::now()));
        let key = track_key(&session);
        let artwork = match self.jpegs.get(&key) {
            Some(made) => made.clone(),
            None => self
                .thumbnail(listing, index, &key, log)
                .and_then(|image| self.jpeg(key.clone(), &session, &image, log)),
        };
        self.shown(&session, &key);
        Some(Track {
            session,
            artwork,
            timeline,
        })
    }

    /// The listed session that counts for `follow`, with `played_last` the
    /// app that played last.
    fn counting(
        &self,
        listed: &[(MediaSession, L::Session)],
        follow: &Follow,
        played_last: Option<&str>,
    ) -> Option<usize> {
        let index = self.sessions.pick(listed, follow);
        // Another app's paused track never takes its place, as on the Mac.
        if let (Follow::AnyApp | Follow::Mix { .. }, Some(app_id)) = (follow, played_last)
            && !index.is_some_and(|index| listed[index].0.playing)
        {
            return listed.iter().position(|(session, _)| {
                session.app_id == app_id
                    && !session.title.trim().is_empty()
                    && follow.admits(session)
            });
        }
        index
    }

    /// The card's track for `follow`, or `None` when no session counts.
    fn card(
        &mut self,
        listing: &mut Listing<L::Session>,
        follow: &Follow,
        log: &DebugLog,
    ) -> Option<CardTrack> {
        let mut index = self.counting(&listing.listed, follow, self.card_played_last.as_deref());
        if index.is_some() {
            self.card_idle_since = None;
        } else if self.card_played_last.is_some()
            && self
                .card_idle_since
                .get_or_insert_with(Instant::now)
                .elapsed()
                >= DROP_AFTER
        {
            (self.card_played_last, self.card_idle_since) = (None, None);
            index = self.sessions.pick(&listing.listed, follow);
        }
        if let Some(session) = index.map(|index| &listing.listed[index].0)
            && session.playing
        {
            self.card_played_last = Some(session.app_id.clone());
        }
        self.log_card(index.map(|index| &listing.listed[index].0), log);
        let index = index?;
        let session = listing.listed[index].0.clone();
        let key = track_key(&session);
        let artwork = match self.tiles.get(&key) {
            Some(made) => made,
            None => self.thumbnail(listing, index, &key, log).and_then(|image| {
                let made = self.sessions.card_artwork(&image);
                let (tile, error) = match made {
                    Ok(tile) if self.held_back(&key) => (tile, None),
                    made => self.tiles.keep(&key, made),
                };
                if let Some(error) = error {
                    log.log(|| {
                        format!(
                            "now playing card: the artwork of \"{}\" couldn't be decoded: {error}",
                            session.title
                        )
                    });
                }
                if let Some(side) = tile.as_ref().map(|tile| tile.side) {
                    log.log(|| format!("now playing card: the cover is {side} px a side"));
                }
                tile
            }),
        };
        self.shown(&session, &key);
        if artwork.is_none()
            && self.tiles.get(&key).is_none()
            && !self.tiles.failed(&key)
            && !self.misses.contains_key(&key)
            && self.uncovered.as_ref() != Some(&key)
        {
            let why = if self.held_back(&key) {
                "its thumbnail is still the last song's"
            } else {
                "the session gives no thumbnail"
            };
            log.log(|| {
                format!(
                    "now playing card: \"{}\" has no cover yet: {why}",
                    session.title
                )
            });
            self.uncovered = Some(key.clone());
        }
        let cover_failed = artwork.is_none()
            && (self.tiles.failed(&key)
                || self
                    .misses
                    .get(&key)
                    .is_some_and(|missed| missed.elapsed() < MISS_RETRY));
        Some(CardTrack {
            app_id: session.app_id,
            title: session.title,
            artist: session.artist,
            playing: session.playing,
            artwork,
            cover_failed,
            modes: self.sessions.modes(&listing.listed[index].1),
            timeline: self
                .sessions
                .timeline(&listing.listed[index].1)
                .ok()
                .and_then(|raw| Timeline::read(raw, wall_ticks(SystemTime::now()), Instant::now())),
        })
    }

    /// Sends `command` to the session that counts for `follow` now.
    fn send(
        &mut self,
        follow: &Follow,
        played_last: Option<&str>,
        command: Transport,
        log: &DebugLog,
    ) {
        let sent = self.sessions.list().and_then(|listed| {
            let Some(index) = self.counting(&listed, follow, played_last) else {
                return Ok(None);
            };
            let (session, entry) = &listed[index];
            let taken = self
                .sessions
                .send(entry, command, Instant::now() + APP_WAIT)?;
            Ok(Some((app_label(&session.app_id).to_owned(), taken)))
        });
        log.log(|| match &sent {
            Ok(Some((player, true))) => format!("now playing card: {command:?} sent to {player}"),
            Ok(Some((player, false))) => {
                format!("now playing card: {player} turned down {command:?}")
            }
            Ok(None) => format!("now playing card: {command:?} found no session that counts"),
            Err(error) => format!("now playing card: {command:?} couldn't be sent: {error}"),
        });
    }

    fn listed(&mut self, log: &DebugLog) -> Vec<(MediaSession, L::Session)> {
        match self.sessions.list() {
            Ok(listed) => {
                if self.failing {
                    self.failing = false;
                    log.log(|| "now playing: reading the media sessions works again".to_owned());
                }
                listed
            }
            Err(error) => {
                if !self.failing {
                    self.failing = true;
                    log.log(|| format!("now playing: reading the media sessions failed: {error}"));
                }
                self.sessions.reset();
                Vec::new()
            }
        }
    }

    fn log_track(&mut self, session: Option<&MediaSession>, log: &DebugLog) {
        if session == self.last_track.as_ref() {
            return;
        }
        self.last_track = session.cloned();
        log.log(|| match session {
            Some(session) => format!(
                "now playing: read \"{}\" by \"{}\" from {} ({})",
                session.title,
                session.artist,
                app_label(&session.app_id),
                if session.playing { "playing" } else { "paused" }
            ),
            None => "now playing: no media session counts".to_owned(),
        });
    }

    fn log_card(&mut self, session: Option<&MediaSession>, log: &DebugLog) {
        if session == self.last_card.as_ref() {
            return;
        }
        self.last_card = session.cloned();
        log.log(|| match session {
            Some(session) => format!(
                "now playing card: shows \"{}\" from {} ({})",
                session.title,
                app_label(&session.app_id),
                if session.playing { "playing" } else { "paused" }
            ),
            None => "now playing card: no media session counts".to_owned(),
        });
    }

    /// The thumbnail of the listing's session at `index`, read at most once
    /// per listing and within [`APP_WAIT`]; `None` while it has none, or
    /// while a failed read waits out [`MISS_RETRY`]. A session without a
    /// thumbnail may get one a moment later, so that is asked again.
    fn thumbnail(
        &mut self,
        listing: &mut Listing<L::Session>,
        index: usize,
        key: &str,
        log: &DebugLog,
    ) -> Option<Vec<u8>> {
        if let Some((_, image)) = listing.thumbnails.iter().find(|(read, _)| *read == index) {
            return image.clone();
        }
        if self
            .misses
            .get(key)
            .is_some_and(|missed| missed.elapsed() < MISS_RETRY)
        {
            return None;
        }
        let (session, entry) = &listing.listed[index];
        let read = self.sessions.thumbnail(entry, Instant::now() + APP_WAIT);
        let image = match read {
            Ok(image) => {
                self.misses.remove(key);
                self.own_cover(session, key, image, log)
            }
            Err(error) => {
                if self.misses.len() >= ARTWORK_CACHE && !self.misses.contains_key(key) {
                    self.misses.clear();
                }
                if self.misses.insert(key.to_owned(), Instant::now()).is_none() {
                    log.log(|| {
                        format!(
                            "now playing: the artwork of \"{}\" couldn't be read: {error}",
                            session.title
                        )
                    });
                }
                None
            }
        };
        listing.thumbnails.push((index, image.clone()));
        image
    }

    /// `image` unless it is still the last album's cover: Spotify gives a
    /// new song's title before its thumbnail. Past [`ART_HOLD`] it is
    /// taken, as another album may share the cover.
    fn own_cover(
        &mut self,
        session: &MediaSession,
        key: &str,
        image: Option<Vec<u8>>,
        log: &DebugLog,
    ) -> Option<Vec<u8>> {
        let image = image?;
        let mut hasher = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&image, &mut hasher);
        let hash = std::hash::Hasher::finish(&hasher);
        if let Some((album, last)) = self.last_cover.get(&session.app_id)
            && album != cover_group(session, key)
            && *last == hash
        {
            let since = match &self.stale {
                Some((stale, since)) if stale == key => *since,
                _ => Instant::now(),
            };
            self.stale = Some((key.to_owned(), since));
            return (since.elapsed() >= ART_HOLD).then_some(image);
        }
        if self.held_back(key) {
            self.stale = None;
        }
        if self.covers.len() >= ARTWORK_CACHE {
            self.covers.clear();
        }
        if self.covers.insert(key.to_owned(), hash) != Some(hash) {
            log.log(|| {
                let size = match self.sessions.image_size(&image) {
                    Ok((width, height)) => format!("{width}x{height}"),
                    Err(_) => "unknown size".to_owned(),
                };
                format!(
                    "Now Playing art source: {size} from {}, \"{}\"",
                    app_label(&session.app_id),
                    session.title
                )
            });
        }
        Some(image)
    }

    fn held_back(&self, key: &str) -> bool {
        self.stale.as_ref().is_some_and(|(stale, _)| stale == key)
    }

    /// Notes the cover of `session`, shown now, as the one its app's next
    /// song can't keep.
    fn shown(&mut self, session: &MediaSession, key: &str) {
        if let Some(hash) = self.covers.get(key)
            && !self.held_back(key)
        {
            self.last_cover.insert(
                session.app_id.clone(),
                (cover_group(session, key).to_owned(), *hash),
            );
        }
    }

    /// Receiver artwork fitted from `image`, kept for the track.
    fn jpeg(
        &mut self,
        key: String,
        session: &MediaSession,
        image: &[u8],
        log: &DebugLog,
    ) -> Option<FittedArtwork> {
        let artwork = match self.sessions.fit_image(image) {
            Ok(Some(artwork)) => Some(artwork),
            Ok(None) => {
                log.log(|| {
                    format!(
                        "now playing: the artwork of \"{}\" doesn't fit",
                        session.title
                    )
                });
                None
            }
            Err(error) => {
                log.log(|| {
                    format!(
                        "now playing: the artwork of \"{}\" couldn't be decoded: {error}",
                        session.title
                    )
                });
                None
            }
        };
        if self.held_back(&key) {
            return artwork;
        }
        if self.jpegs.len() >= ARTWORK_CACHE {
            self.jpegs.clear();
        }
        self.jpegs.insert(key, artwork.clone());
        artwork
    }
}

fn track_key(session: &MediaSession) -> String {
    format!("{}|{}|{}", session.app_id, session.title, session.album)
}

/// What a track shares its cover with: its album, or only itself when it
/// has none.
fn cover_group<'a>(session: &'a MediaSession, key: &'a str) -> &'a str {
    if session.album.is_empty() {
        key
    } else {
        &session.album
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    #[derive(Clone, Copy)]
    enum Thumbnail {
        Image,
        /// Another song's cover.
        Other,
        /// Never read in time.
        Hung,
        /// The app has no cover for the track yet.
        Empty,
        /// Read, but not an image.
        Undecodable,
    }

    #[derive(Default)]
    struct Counts {
        lists: AtomicUsize,
        thumbnails: AtomicUsize,
        sends: AtomicUsize,
        /// The app IDs of the sessions sent to.
        sent_to: Mutex<Vec<String>>,
        ended: AtomicBool,
        /// What the thread watches the sessions with.
        changed: Mutex<Option<Changed>>,
        /// Every session lists as paused from now on.
        paused: AtomicBool,
        /// When the last thumbnail read was asked for, and its deadline.
        thumbnail_asked: Mutex<Option<(Instant, Instant)>>,
    }

    impl Counts {
        fn lists(&self) -> usize {
            self.lists.load(Ordering::SeqCst)
        }

        fn thumbnails(&self) -> usize {
            self.thumbnails.load(Ordering::SeqCst)
        }
    }

    struct Fake {
        thumbnail: Thumbnail,
        sessions: Vec<MediaSession>,
        counts: Arc<Counts>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.counts.ended.store(true, Ordering::SeqCst);
        }
    }

    const IMAGE: &[u8] = b"image";
    const OTHER: &[u8] = b"other";
    const JPEG: &[u8] = b"jpeg";
    const NOT_AN_IMAGE: &[u8] = b"text";

    impl SessionList for Fake {
        type Session = String;

        fn list(&mut self) -> Result<Vec<(MediaSession, String)>, String> {
            self.counts.lists.fetch_add(1, Ordering::SeqCst);
            let paused = self.counts.paused.load(Ordering::SeqCst);
            Ok(self
                .sessions
                .iter()
                .map(|s| {
                    let mut s = s.clone();
                    if paused {
                        (s.playing, s.paused) = (false, true);
                    }
                    let app_id = s.app_id.clone();
                    (s, app_id)
                })
                .collect())
        }

        fn thumbnail(&self, _: &String, deadline: Instant) -> Result<Option<Vec<u8>>, String> {
            self.counts.thumbnails.fetch_add(1, Ordering::SeqCst);
            match self.thumbnail {
                Thumbnail::Image => Ok(Some(IMAGE.to_vec())),
                Thumbnail::Other => Ok(Some(OTHER.to_vec())),
                Thumbnail::Empty => Ok(None),
                Thumbnail::Undecodable => Ok(Some(NOT_AN_IMAGE.to_vec())),
                Thumbnail::Hung => {
                    *self.counts.thumbnail_asked.lock().unwrap() = Some((Instant::now(), deadline));
                    // Woken a wait late, as a loaded PC wakes a thread.
                    thread::sleep(deadline.saturating_duration_since(Instant::now()) + APP_WAIT);
                    Err("the app didn't answer in time".to_owned())
                }
            }
        }

        fn timeline(&self, _: &String) -> Result<RawTimeline, String> {
            Ok(TIMELINE)
        }

        fn send(&self, app_id: &String, _: Transport, _: Instant) -> Result<bool, String> {
            self.counts.sends.fetch_add(1, Ordering::SeqCst);
            self.counts.sent_to.lock().unwrap().push(app_id.clone());
            Ok(true)
        }

        fn reset(&mut self) {}

        fn fit_image(&self, image: &[u8]) -> Result<Option<FittedArtwork>, String> {
            if image == NOT_AN_IMAGE {
                return Err("not an image".to_owned());
            }
            if image == OTHER {
                return Ok(Some(FittedArtwork::single(OTHER.into())));
            }
            assert_eq!(image, IMAGE);
            Ok(Some(FittedArtwork::single(JPEG.into())))
        }

        fn card_artwork(&self, image: &[u8]) -> Result<Option<CardArtwork>, String> {
            if image == NOT_AN_IMAGE {
                return Err("not an image".to_owned());
            }
            if image == OTHER {
                return Ok(Some(CardArtwork::new(1, [255u8, 0, 0, 255])));
            }
            assert_eq!(image, IMAGE);
            Ok(Some(CardArtwork::new(1, [0u8, 0, 0, 255])))
        }

        fn image_size(&self, _: &[u8]) -> Result<(u32, u32), String> {
            Ok((1, 1))
        }

        fn icon(&self, _: &DebugLog) -> Option<FittedArtwork> {
            Some(FittedArtwork::single(JPEG.into()))
        }

        fn watch(&mut self, changed: Changed) {
            *self.counts.changed.lock().unwrap() = Some(changed);
        }
    }

    /// 50 s into a 200 s track that starts at 10 s, with no update time.
    const TIMELINE: RawTimeline = RawTimeline {
        start: 100_000_000,
        end: 2_100_000_000,
        position: 600_000_000,
        updated: 0,
    };

    fn playing() -> MediaSession {
        MediaSession {
            app_id: "Spotify.exe".to_owned(),
            executable: None,
            title: "Song".to_owned(),
            artist: "Artist".to_owned(),
            album: "Album".to_owned(),
            playing: true,
            paused: false,
        }
    }

    fn fake(thumbnail: Thumbnail) -> (Fake, Arc<Counts>) {
        let counts = Arc::new(Counts::default());
        let fake = Fake {
            thumbnail,
            sessions: vec![playing()],
            counts: counts.clone(),
        };
        (fake, counts)
    }

    /// One poll for both readers, as the thread makes it.
    fn poll(reader: &mut Reader<Fake>) -> (Option<Track>, Option<CardTrack>) {
        let log = DebugLog::default();
        let mut listing = reader.listing(&log);
        let track = reader.track(&mut listing, &Follow::AnyApp, None, &log);
        let card = reader.card(&mut listing, &Follow::AnyApp, &log);
        (track, card)
    }

    // covers: S218
    #[test]
    fn a_mix_of_apps_never_reads_a_player_it_leaves_out() {
        use crate::ui_model::{Backend, MockBackend};
        let (mut fake, _) = fake(Thumbnail::Image);
        let probe = MediaSession {
            app_id: "Probe.exe".to_owned(),
            title: "Probe".to_owned(),
            ..playing()
        };
        fake.sessions.push(probe);
        let mut reader = Reader::new(fake);
        let log = DebugLog::default();
        let mut state = MockBackend::new().snapshot();
        for mix in ["mix:except:spotify.exe", "mix:only:probe.exe"] {
            state.source_id = mix.into();
            let follow = follow_for(CardSource::of(&state).expect("a mix has a card source"));
            let mut listing = reader.listing(&log);
            let card = reader.card(&mut listing, &follow, &log);
            assert_eq!(
                card.map(|card| card.app_id).as_deref(),
                Some("Probe.exe"),
                "{mix} read a player the mix leaves out"
            );
        }
    }

    // covers: S218
    #[test]
    fn one_listing_and_one_thumbnail_serve_both_readers() {
        let (fake, counts) = fake(Thumbnail::Image);
        let mut reader = Reader::new(fake);
        let (track, card) = poll(&mut reader);
        assert_eq!(counts.lists(), 1, "one listing serves both readers");
        assert_eq!(counts.thumbnails(), 1, "one thumbnail read serves both");
        let track = track.expect("the receivers get the track");
        assert_eq!(track.session, playing());
        assert_eq!(track.artwork, Some(FittedArtwork::single(JPEG.into())));
        let timeline = track.timeline.expect("the track carries its timeline");
        assert_eq!(
            (timeline.elapsed, timeline.length, timeline.raw),
            (Duration::from_secs(50), Duration::from_secs(200), TIMELINE)
        );
        let card = card.expect("the card gets the track");
        assert_eq!((card.title.as_str(), card.playing), ("Song", true));
        assert!(card.artwork.is_some() && !card.cover_failed);
        let _ = poll(&mut reader);
        assert_eq!(counts.lists(), 2);
        assert_eq!(counts.thumbnails(), 1, "artwork is made once per track");
    }

    #[test]
    fn a_hung_thumbnail_leaves_the_track_without_artwork_in_time() {
        let (fake, counts) = fake(Thumbnail::Hung);
        let mut reader = Reader::new(fake);
        let started = Instant::now();
        let (track, card) = poll(&mut reader);
        let (asked, deadline) = counts.thumbnail_asked.lock().unwrap().expect("it was read");
        assert!(deadline >= started + APP_WAIT && deadline <= asked + APP_WAIT);
        assert_eq!(counts.thumbnails(), 1, "one wait covers both readers");
        let track = track.expect("the track still shows");
        assert_eq!((track.session, track.artwork), (playing(), None));
        let card = card.expect("the card still shows");
        assert_eq!((card.title.as_str(), card.artwork), ("Song", None));
        assert!(card.cover_failed, "no cover is on its way");
    }

    #[test]
    fn a_track_with_no_cover_yet_has_not_failed_it() {
        let (fake, _) = fake(Thumbnail::Empty);
        let mut reader = Reader::new(fake);
        let (_, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert_eq!(card.artwork, None);
        assert!(!card.cover_failed, "a cover may come a moment later");
    }

    /// Windows debug log, 2026-11-17 18:21: Spotify's "Bouncin'" went up
    /// without a cover and the log said nothing about why.
    #[test]
    fn a_track_whose_session_gives_no_thumbnail_is_logged_once() {
        let dir = crate::debug_log::test_dir("card-no-thumbnail");
        let path = dir.join("log.txt");
        let log = DebugLog::new(Some(path.clone()));
        let (fake, _) = fake(Thumbnail::Empty);
        let mut reader = Reader::new(fake);
        for _ in 0..3 {
            let mut listing = reader.listing(&log);
            let _ = reader.card(&mut listing, &Follow::AnyApp, &log);
        }
        assert!(log.flush(Duration::from_secs(5)));
        let said = crate::debug_log::read_messages(&path)
            .into_iter()
            .filter(|line| line.contains("no cover"))
            .collect::<Vec<_>>();
        assert_eq!(
            said,
            ["now playing card: \"Song\" has no cover yet: the session gives no thumbnail"]
        );
    }

    // covers: S170 (no line holds a path under the user's profile)
    #[test]
    fn the_log_names_a_player_whose_id_is_a_path_by_its_file() {
        let dir = crate::debug_log::test_dir("player-id-path");
        let path = dir.join("log.txt");
        let log = DebugLog::new(Some(path.clone()));
        let (mut fake, _) = fake(Thumbnail::Image);
        fake.sessions[0].app_id = r"D:\Profiles\me\player.exe".to_owned();
        let mut reader = Reader::new(fake);
        let mut listing = reader.listing(&log);
        let _ = reader.track(&mut listing, &Follow::AnyApp, None, &log);
        let _ = reader.card(&mut listing, &Follow::AnyApp, &log);
        reader.send(&Follow::AnyApp, None, Transport::Play, &log);
        assert!(log.flush(Duration::from_secs(5)));
        let said = crate::debug_log::read_messages(&path);
        let named = said.iter().filter(|line| line.contains("player.exe"));
        assert_eq!(named.count(), 4, "{said:#?}");
        assert!(
            !said.iter().any(|line| line.contains("Profiles")),
            "{said:#?}"
        );
    }

    /// Windows debug log, 2026-11-18 03:41: Spotify's "Missing You" showed
    /// without a cover; its thumbnail can come after the title.
    #[test]
    fn a_thumbnail_that_comes_after_the_title_reaches_both_readers() {
        let (fake, _) = fake(Thumbnail::Empty);
        let mut reader = Reader::new(fake);
        let (track, card) = poll(&mut reader);
        assert!(track.is_some_and(|track| track.artwork.is_none()));
        assert!(card.is_some_and(|card| card.artwork.is_none()));
        reader.sessions.thumbnail = Thumbnail::Image;
        let (track, card) = poll(&mut reader);
        assert!(track.is_some_and(|track| track.artwork.is_some()));
        assert!(card.is_some_and(|card| card.artwork.is_some()));
    }

    /// Spotify can give the next song's title while its thumbnail is still
    /// the last song's.
    #[test]
    fn a_title_that_comes_before_its_thumbnail_never_keeps_the_last_songs_cover() {
        let (fake, _) = fake(Thumbnail::Other);
        let mut reader = Reader::new(fake);
        let last = poll(&mut reader).1.and_then(|card| card.artwork);
        assert!(last.is_some());
        reader.sessions.sessions[0] = MediaSession {
            title: "Next".to_owned(),
            album: "Next album".to_owned(),
            ..playing()
        };
        let (track, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert_eq!(card.title, "Next");
        assert!(
            card.artwork.is_none(),
            "the last song's cover is not this one's"
        );
        assert!(!card.cover_failed, "its own cover is on its way");
        assert!(track.is_some_and(|track| track.artwork.is_none()));
        reader.sessions.thumbnail = Thumbnail::Image;
        let (track, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert!(card.artwork.is_some() && card.artwork != last);
        assert_eq!(
            track.and_then(|track| track.artwork),
            Some(FittedArtwork::single(JPEG.into()))
        );
    }

    /// A browser video has no album, so two videos are told apart by title.
    #[test]
    fn a_video_with_no_album_that_comes_before_its_thumbnail_never_keeps_the_last_cover() {
        let (fake, _) = fake(Thumbnail::Other);
        let mut reader = Reader::new(fake);
        let video = |title: &str| MediaSession {
            app_id: "chrome.exe".to_owned(),
            title: title.to_owned(),
            album: String::new(),
            ..playing()
        };
        reader.sessions.sessions[0] = video("First video");
        assert!(
            poll(&mut reader)
                .1
                .is_some_and(|card| card.artwork.is_some())
        );
        reader.sessions.sessions[0] = video("Next video");
        let (track, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert_eq!(card.title, "Next video");
        assert!(
            card.artwork.is_none(),
            "the last video's cover is not this one's"
        );
        assert!(track.is_some_and(|track| track.artwork.is_none()));
    }

    /// The cover a new song is checked against is the one shown last, also
    /// when that song's cover was made before.
    #[test]
    fn a_song_shown_from_the_cache_is_the_one_whose_cover_a_new_song_cant_keep() {
        let (fake, _) = fake(Thumbnail::Other);
        let mut reader = Reader::new(fake);
        let last = poll(&mut reader).1.and_then(|card| card.artwork);
        let song = |title: &str, album: &str| MediaSession {
            title: title.to_owned(),
            album: album.to_owned(),
            ..playing()
        };
        reader.sessions.sessions[0] = song("Before", "Before album");
        reader.sessions.thumbnail = Thumbnail::Image;
        let _ = poll(&mut reader);
        reader.sessions.sessions[0] = playing();
        reader.sessions.thumbnail = Thumbnail::Other;
        let card = poll(&mut reader).1.expect("the card shows");
        assert_eq!(card.artwork, last, "the song is shown from the cache");
        reader.sessions.sessions[0] = song("Next", "Next album");
        let (track, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert!(
            card.artwork.is_none(),
            "the last song's cover is not this one's"
        );
        assert!(track.is_some_and(|track| track.artwork.is_none()));
    }

    #[test]
    fn a_cover_taken_past_the_hold_is_read_again_until_it_changes() {
        let (fake, counts) = fake(Thumbnail::Other);
        let mut reader = Reader::new(fake);
        let last = poll(&mut reader).1.and_then(|card| card.artwork);
        reader.sessions.sessions[0] = MediaSession {
            title: "Next".to_owned(),
            album: "Next album".to_owned(),
            ..playing()
        };
        let _ = poll(&mut reader);
        let key = track_key(&reader.sessions.sessions[0]);
        reader.stale = Instant::now()
            .checked_sub(ART_HOLD)
            .map(|since| (key, since));
        let read = counts.thumbnails();
        for _ in 0..2 {
            let card = poll(&mut reader).1.expect("the card shows");
            assert_eq!(card.artwork, last, "past the hold the cover is taken");
        }
        assert_eq!(counts.thumbnails(), read + 2, "and read again each poll");
        reader.sessions.thumbnail = Thumbnail::Image;
        let card = poll(&mut reader).1.expect("the card shows");
        assert!(card.artwork.is_some() && card.artwork != last);
    }

    #[test]
    fn a_good_cover_after_a_decode_failure_clears_it() {
        let (fake, _) = fake(Thumbnail::Undecodable);
        let mut reader = Reader::new(fake);
        let (_, card) = poll(&mut reader);
        assert!(card.is_some_and(|card| card.cover_failed));
        reader.sessions.thumbnail = Thumbnail::Image;
        let (_, card) = poll(&mut reader);
        let card = card.expect("the card shows");
        assert!(card.artwork.is_some() && !card.cover_failed);
    }

    #[test]
    fn a_hung_thumbnail_is_tried_once_per_track_not_once_per_poll() {
        let (fake, counts) = fake(Thumbnail::Hung);
        let mut reader = Reader::new(fake);
        let _ = poll(&mut reader);
        let started = Instant::now();
        for _ in 0..3 {
            let (track, card) = poll(&mut reader);
            assert!(track.is_some_and(|track| track.artwork.is_none()));
            assert!(card.is_some_and(|card| card.cover_failed));
        }
        assert!(started.elapsed() < APP_WAIT, "later polls don't wait");
        assert_eq!(counts.thumbnails(), 1);
    }

    // covers: S218
    #[test]
    fn with_none_playing_the_app_that_played_last_is_read_or_none() {
        let paused = |app_id: &str, title: &str| MediaSession {
            app_id: app_id.to_owned(),
            title: title.to_owned(),
            playing: false,
            paused: true,
            ..playing()
        };
        let (mut fake, _) = fake(Thumbnail::Image);
        fake.sessions = vec![paused("Chrome", "Video"), paused("Spotify.exe", "Song")];
        let mut reader = Reader::new(fake);
        let log = DebugLog::default();
        let mut read = |played_last: Option<&str>| {
            let mut listing = reader.listing(&log);
            let track = reader.track(&mut listing, &Follow::AnyApp, played_last, &log);
            track.map(|track| track.session.title)
        };
        assert_eq!(read(Some("Spotify.exe")).as_deref(), Some("Song"));
        assert_eq!(read(None).as_deref(), Some("Video"));
        assert_eq!(read(Some("Vlc.exe")), None, "it quit");
    }

    // covers: S274
    #[test]
    fn a_button_goes_to_the_session_that_counts() {
        let (mut fake, counts) = fake(Thumbnail::Image);
        fake.sessions.clear();
        let mut reader = Reader::new(fake);
        reader.send(&Follow::AnyApp, None, Transport::Next, &DebugLog::default());
        assert_eq!(counts.sends.load(Ordering::SeqCst), 0, "no session counts");
        reader.sessions.sessions.push(playing());
        reader.send(&Follow::AnyApp, None, Transport::Next, &DebugLog::default());
        assert_eq!(counts.sends.load(Ordering::SeqCst), 1);
    }

    // covers: S218, S274
    #[test]
    fn a_remote_button_goes_to_the_paused_session_the_receivers_read() {
        let paused = |app_id: &str, title: &str| MediaSession {
            app_id: app_id.to_owned(),
            title: title.to_owned(),
            playing: false,
            paused: true,
            ..playing()
        };
        let (mut fake, counts) = fake(Thumbnail::Image);
        fake.sessions = vec![paused("Chrome", "Video"), paused("Spotify.exe", "Song")];
        let (mut track, _card) = spawn(
            move || Ok(fake),
            Duration::from_millis(10),
            DebugLog::default(),
        );
        track.follow(Some(Follow::AnyApp));
        track.played_last(Some("Spotify.exe"));
        track.send(Transport::PlayPause);
        let deadline = Instant::now() + Duration::from_secs(10);
        while counts.sends.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "nothing was sent");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*counts.sent_to.lock().unwrap(), ["Spotify.exe"]);
    }

    // covers: S218, S274
    #[test]
    fn the_card_keeps_the_app_just_paused_over_a_paused_one_listed_first() {
        let probe = |plays: bool| MediaSession {
            app_id: "Probe.exe".to_owned(),
            title: "Probe".to_owned(),
            playing: plays,
            paused: !plays,
            ..playing()
        };
        let (mut fake, _) = fake(Thumbnail::Image);
        let spotify = MediaSession {
            playing: false,
            paused: true,
            ..playing()
        };
        fake.sessions = vec![spotify, probe(true)];
        let mut reader = Reader::new(fake);
        let shown = |card: Option<CardTrack>| card.map(|card| (card.app_id, card.playing));
        assert_eq!(
            shown(poll(&mut reader).1),
            Some(("Probe.exe".to_owned(), true))
        );
        reader.sessions.sessions[1] = probe(false);
        assert_eq!(
            shown(poll(&mut reader).1),
            Some(("Probe.exe".to_owned(), false)),
            "another app's paused track took the place of the one just paused"
        );
        let (mut mixed, _) = self::fake(Thumbnail::Image);
        mixed.sessions = vec![reader.sessions.sessions[0].clone(), probe(true)];
        let mut mixed = Reader::new(mixed);
        let mix = Follow::Mix {
            executables: vec!["Chat.exe".to_owned()],
            except: true,
        };
        let log = DebugLog::default();
        for plays in [true, false] {
            mixed.sessions.sessions[1] = probe(plays);
            let mut listing = mixed.listing(&log);
            assert_eq!(
                shown(mixed.card(&mut listing, &mix, &log)),
                Some(("Probe.exe".to_owned(), plays)),
                "in a mix, another app's paused track took the place of the one just paused"
            );
        }
        let (mut second, counts) = self::fake(Thumbnail::Image);
        second.sessions = vec![reader.sessions.sessions[0].clone(), probe(true)];
        let (_track, mut card) = spawn(
            move || Ok(second),
            Duration::from_millis(10),
            DebugLog::default(),
        );
        card.follow(Some(CardSource::AnyApp));
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut wait_for = |playing: bool| {
            while !card
                .take_reading()
                .flatten()
                .is_some_and(|read| read.app_id == "Probe.exe" && read.playing == playing)
            {
                assert!(Instant::now() < deadline, "the card never read the probe");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(true);
        counts.paused.store(true, Ordering::SeqCst);
        wait_for(false);
        card.send(Transport::PlayPause);
        while counts.sends.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "nothing was sent");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*counts.sent_to.lock().unwrap(), ["Probe.exe"]);
    }

    // covers: S218, S274
    #[test]
    fn the_card_lets_go_of_an_app_whose_session_stays_untitled_for_the_drop_time() {
        let (mut fake, _) = fake(Thumbnail::Image);
        let spotify = MediaSession {
            playing: false,
            paused: true,
            ..playing()
        };
        let probe = MediaSession {
            app_id: "Probe.exe".to_owned(),
            title: "Probe".to_owned(),
            ..playing()
        };
        fake.sessions = vec![spotify, probe];
        let mut reader = Reader::new(fake);
        let shown = |card: Option<CardTrack>| card.map(|card| card.app_id);
        assert_eq!(shown(poll(&mut reader).1).as_deref(), Some("Probe.exe"));
        let untitled = &mut reader.sessions.sessions[1];
        (untitled.title, untitled.playing, untitled.paused) = (String::new(), false, true);
        assert_eq!(
            shown(poll(&mut reader).1),
            None,
            "held while it may come back"
        );
        thread::sleep(crate::audio::now_playing::DROP_AFTER + Duration::from_millis(100));
        assert_eq!(
            shown(poll(&mut reader).1).as_deref(),
            Some("Spotify.exe"),
            "an untitled session kept the card hidden past the drop time"
        );
    }

    // covers: S218, S421
    #[test]
    fn a_change_the_system_reports_is_read_at_once_not_at_the_next_poll() {
        let (fake, counts) = fake(Thumbnail::Image);
        let (mut track, _card) = spawn(
            move || Ok(fake),
            Duration::from_secs(10),
            DebugLog::default(),
        );
        track.follow(Some(Follow::AnyApp));
        let reads = |track: &mut MediaSessionReader, playing: bool| {
            track
                .take_reading()
                .and_then(|reading| reading.track)
                .is_some_and(|read| read.session.playing == playing)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !reads(&mut track, true) {
            assert!(Instant::now() < deadline, "no first reading");
            thread::sleep(Duration::from_millis(5));
        }
        counts.paused.store(true, Ordering::SeqCst);
        let changed = counts.changed.lock().unwrap().clone();
        changed.expect("the thread watches the sessions").notify();
        let deadline = Instant::now() + Duration::from_millis(100);
        while !reads(&mut track, false) {
            assert!(Instant::now() < deadline, "the pause waited for the poll");
            thread::sleep(Duration::from_millis(2));
        }
    }

    // covers: S218, S274, S421
    #[test]
    fn a_reported_change_wakes_the_card_with_its_reading_long_before_the_poll() {
        let (fake, counts) = fake(Thumbnail::Image);
        let (_track, mut card) = spawn(
            move || Ok(fake),
            Duration::from_secs(10),
            DebugLog::default(),
        );
        let (woken, wakes) = std::sync::mpsc::channel();
        card.on_reading(Arc::new(move || {
            let _ = woken.send(());
        }));
        card.follow(Some(CardSource::AnyApp));
        let shows = |card: &mut MediaCardReader, playing: bool| {
            card.take_reading()
                .flatten()
                .is_some_and(|read| read.playing == playing)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !shows(&mut card, true) {
            assert!(Instant::now() < deadline, "no first reading");
            thread::sleep(Duration::from_millis(5));
        }
        wakes
            .recv_timeout(Duration::from_secs(5))
            .expect("the first reading woke the card");
        while wakes.try_recv().is_ok() {}
        counts.paused.store(true, Ordering::SeqCst);
        let changed = counts.changed.lock().unwrap().clone();
        changed.expect("the thread watches the sessions").notify();
        wakes
            .recv_timeout(Duration::from_millis(100))
            .expect("the card was woken for the pause");
        assert!(shows(&mut card, false), "the wake came before the reading");
    }

    // covers: S218, S421
    #[test]
    fn a_burst_of_changes_is_read_once_until_the_gap_passes() {
        let (fake, counts) = fake(Thumbnail::Image);
        let (mut track, _card) = spawn(
            move || Ok(fake),
            Duration::from_secs(10),
            DebugLog::default(),
        );
        track.follow(Some(Follow::AnyApp));
        let deadline = Instant::now() + Duration::from_secs(5);
        while track.take_reading().is_none() {
            assert!(Instant::now() < deadline, "no first reading");
            thread::sleep(Duration::from_millis(5));
        }
        let changed = counts.changed.lock().unwrap().clone();
        let changed = changed.expect("the thread watches the sessions");
        let (before, burst) = (counts.lists(), Instant::now());
        while burst.elapsed() < Duration::from_millis(200) {
            changed.notify();
            thread::sleep(Duration::from_millis(5));
        }
        let lists = counts.lists() - before;
        assert!(lists <= 2, "{lists} listings for one burst");
    }

    #[test]
    fn sessions_that_cant_be_opened_leave_both_readers_without_readings() {
        let (mut track, mut card) = spawn(
            || Err::<Fake, _>("no sessions here".to_owned()),
            Duration::from_millis(10),
            DebugLog::default(),
        );
        track.follow(Some(Follow::AnyApp));
        card.follow(Some(CardSource::AnyApp));
        thread::sleep(Duration::from_millis(100));
        assert_eq!(track.take_reading(), None);
        assert_eq!(card.take_reading(), None);
    }

    #[test]
    fn one_thread_reads_for_both_readers_and_rests_when_neither_follows() {
        let poll = Duration::from_millis(50);
        let (fake, counts) = fake(Thumbnail::Image);
        let (mut track, mut card) = spawn(move || Ok(fake), poll, DebugLog::default());
        track.follow(Some(Follow::AnyApp));
        card.follow(Some(CardSource::AnyApp));
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut track_read, mut card_read) = (false, false);
        while !(track_read && card_read) {
            assert!(Instant::now() < deadline, "no reading");
            track_read |= track.take_reading().is_some_and(|r| r.track.is_some());
            card_read |= card.take_reading().is_some_and(|r| r.is_some());
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(track.icon(), Some(FittedArtwork::single(JPEG.into())));
        let (before, started) = (counts.lists(), Instant::now());
        thread::sleep(Duration::from_millis(600));
        let lists = counts.lists() - before;
        let polls = started.elapsed().as_millis() / poll.as_millis() + 1;
        assert!(
            lists as u128 <= polls,
            "{lists} listings in {polls} polls: one per poll serves both"
        );
        track.follow(None);
        card.follow(None);
        // A listing a slow runner paused mid-way may still land; wait for two quiet polls.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut resting = counts.lists();
        loop {
            thread::sleep(poll * 2);
            let now = counts.lists();
            if now == resting {
                break;
            }
            assert!(Instant::now() < deadline, "the reader never rests");
            resting = now;
        }
        thread::sleep(poll * 6);
        assert_eq!(counts.lists(), resting, "nothing is read while unfollowed");
        drop(track);
        assert!(
            !counts.ended.load(Ordering::SeqCst),
            "the card still holds it"
        );
        drop(card);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !counts.ended.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the thread didn't end");
            thread::sleep(Duration::from_millis(5));
        }
    }
}
