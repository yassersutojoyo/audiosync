//! The Now Playing card in the main window, as on the Mac: the track of the
//! media session that counts for the chosen source, with its artwork, and
//! Previous, Play or Pause, and Next for that session.
//!
//! The sessions are Windows' system media transport controls, read through
//! [`MediaControls`] (on Windows, the card's half of
//! `audio::wasapi::read_media_sessions`; a fake in tests). They are read
//! only while the main window shows, as the Mac reads its players only
//! while the window or a receiver needs them. With the whole system as the
//! source, the session that plays counts, else the first paused one; with
//! a mix of apps, the same among the apps it captures; with one app, that
//! app's own; an input device has none, so the card hides. Without a session that counts, the card hides too,
//! after [`GAP_GRACE`].
//!
//! The card keeps the last track while the window is hidden, so it shows at
//! once when the window comes back, and changes with the first new reading.

#[cfg(any(windows, target_os = "linux", test))]
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::audio::now_playing::{RawTimeline, Timeline, same_place};
use crate::track_slide::PRESS_WINDOW;
use crate::ui_model::AppState;
use crate::window_rules::Rgb;

/// Which sessions count for the card, from the chosen source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardSource {
    /// The whole system: any app's session.
    AnyApp,
    /// One app, by its executable's file name and its process ID: its own
    /// session only.
    App {
        executable: String,
        pid: Option<u32>,
    },
    /// A mix of apps: the sessions of the apps it captures.
    Mix {
        executables: Vec<String>,
        except: bool,
    },
}

impl CardSource {
    /// The card's source for the source the main window shows as chosen;
    /// `None` for an input device, which has no media session.
    pub fn of(state: &AppState) -> Option<CardSource> {
        let id = state.source_id.as_str();
        if id == "system" {
            return Some(CardSource::AnyApp);
        }
        // Mix sources are `mix:only:<executables>` or `mix:except:<executables>`.
        if let Some(mix) = id.strip_prefix("mix:") {
            let (mode, executables) = mix.split_once(':')?;
            return Some(CardSource::Mix {
                executables: executables.split(',').map(str::to_owned).collect(),
                except: mode == "except",
            });
        }
        // App sources are `app:<pid>:<executable>`.
        let (pid, executable) = id.strip_prefix("app:")?.split_once(':')?;
        Some(CardSource::App {
            executable: executable.to_owned(),
            pid: pid.parse().ok(),
        })
    }
}

/// A button of the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Previous,
    PlayPause,
    /// Play, never the toggle: the wake's resume (S465).
    Play,
    Next,
    /// Shuffle turned on (true) or off.
    Shuffle(bool),
    Repeat(Repeat),
}

/// A player's repeat setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    Off,
    All,
    One,
}

impl Repeat {
    /// The setting a click on the repeat button asks for: off, all, one,
    /// then off again.
    pub fn next(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

/// Shuffle and repeat as the session reports them; `None` where it doesn't
/// take that command or doesn't say, which hides the button.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayModes {
    pub shuffle: Option<bool>,
    pub repeat: Option<Repeat>,
}

impl PlayModes {
    /// From a session's playback info: whether it takes shuffle and repeat,
    /// and their state, `repeat` as Windows numbers it (0 none, 1 track,
    /// 2 list).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn read(
        shuffle_enabled: bool,
        shuffle: Option<bool>,
        repeat_enabled: bool,
        repeat: Option<i32>,
    ) -> PlayModes {
        PlayModes {
            shuffle: shuffle.filter(|_| shuffle_enabled),
            repeat: match repeat.filter(|_| repeat_enabled) {
                Some(0) => Some(Repeat::Off),
                Some(1) => Some(Repeat::One),
                Some(2) => Some(Repeat::All),
                _ => None,
            },
        }
    }
}

/// A track's artwork for the card: square, premultiplied RGBA, with its
/// band colours ([`crate::ambient::cover_bands`]).
#[derive(Clone, Debug)]
pub struct CardArtwork {
    pub side: u32,
    /// Shared with every image the window makes of it, never copied again.
    pub pixels: slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    pub bands: [Rgb; 3],
}

impl CardArtwork {
    /// Copies the pixels into the window's buffer and measures the bands
    /// here, on the thread that decoded the cover, so a song change does no
    /// per-pixel work on the UI thread.
    pub fn new(side: u32, rgba: impl AsRef<[u8]>) -> Self {
        let rgba = rgba.as_ref();
        let bands = crate::ambient::cover_bands(rgba, side);
        let pixels = slint::SharedPixelBuffer::clone_from_slice(rgba, side, side);
        Self {
            side,
            pixels,
            bands,
        }
    }

    pub fn rgba(&self) -> &[u8] {
        self.pixels.as_bytes()
    }
}

// The bands follow from the pixels.
impl PartialEq for CardArtwork {
    fn eq(&self, other: &Self) -> bool {
        self.side == other.side && self.rgba() == other.rgba()
    }
}

impl Eq for CardArtwork {}

/// The most pixels a side the card's artwork has: the main window's widest
/// cover, 248 px, at 250 %.
#[cfg(any(windows, target_os = "linux", test))]
const ARTWORK_SIDE: u32 = 640;

/// The main window's widest cover: its widest left column, 280 px, less
/// the 14 px the block around the cover leaves on each side.
#[cfg(any(windows, target_os = "linux", test))]
const WIDEST_TILE: u32 = 252;

/// The main window's scale factor in hundredths, which covers are made at.
#[cfg(any(windows, target_os = "linux", test))]
static COVER_SCALE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);

/// Makes the next covers for a window at `scale`.
#[cfg(any(windows, target_os = "linux", test))]
pub fn set_cover_scale(scale: f32) {
    let percent = (scale * 100.0).round().max(1.0) as u32;
    COVER_SCALE.store(percent, std::sync::atomic::Ordering::Relaxed);
}

/// How many pixels a side the card's artwork has: the widest cover at the
/// window's scale factor, up to [`ARTWORK_SIDE`], so a small thumbnail is
/// scaled up once, smoothly, rather than stretched by the window.
#[cfg(any(windows, target_os = "linux", test))]
pub fn card_side() -> u32 {
    side_at(COVER_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(any(windows, target_os = "linux", test))]
fn side_at(percent: u32) -> u32 {
    (WIDEST_TILE * percent).div_ceil(100).clamp(1, ARTWORK_SIDE)
}

/// The most a cover's longer side keeps before scaling, in multiples of its
/// shorter side, so a thin image still shows as more than a line.
#[cfg(any(windows, target_os = "linux", test))]
const COVER_TRIM: u32 = 4;

/// The centred part of a `width` × `height` image that is scaled into the
/// tile, as (x, y, width, height): its longer side at most
/// [`COVER_TRIM`] times its shorter, trimmed evenly so its centre stays put.
#[cfg(any(windows, target_os = "linux", test))]
pub fn cover_region(width: u32, height: u32) -> (u32, u32, u32, u32) {
    let longest = width.min(height).max(1).saturating_mul(COVER_TRIM);
    let trimmed = |length: u32| match length.checked_sub(longest) {
        Some(over) if over > 0 => longest + over % 2,
        _ => length,
    };
    let (kept_width, kept_height) = (trimmed(width), trimmed(height));
    (
        (width - kept_width) / 2,
        (height - kept_height) / 2,
        kept_width,
        kept_height,
    )
}

/// The size an image of `width` × `height` is scaled to so that all of it
/// fits a `side` × `side` square, its longer side `side`, as the Mac's tile
/// shows it ([`framed_cover`]); only its [`cover_region`] is scaled.
#[cfg(any(windows, target_os = "linux", test))]
pub fn cover_size(width: u32, height: u32, side: u32) -> (u32, u32) {
    let (_, _, width, height) = cover_region(width, height);
    let longer = u64::from(width.max(height).max(1));
    let scaled = |length: u32| {
        let length = (u64::from(length) * u64::from(side) + longer / 2) / longer;
        u32::try_from(length)
            .unwrap_or(u32::MAX)
            .clamp(1, side.max(1))
    };
    (scaled(width), scaled(height))
}

/// The fill behind a cover, as the Mac's `CoverFrame` draws it: the
/// picture enlarged [`FILL_SCALE`] times past covering the tile, blurred by
/// [`FILL_BLUR`] of the tile's side, saturated [`FILL_SATURATION`] times
/// and [`FILL_OPACITY`] opaque over the tile's white or black backing.
#[cfg(any(windows, target_os = "linux", test))]
const FILL_SCALE: f32 = 1.2;
#[cfg(any(windows, target_os = "linux", test))]
const FILL_BLUR: f32 = 0.08;
#[cfg(any(windows, target_os = "linux", test))]
const FILL_SATURATION: f32 = 1.15;
#[cfg(any(windows, target_os = "linux", test))]
const FILL_OPACITY: f32 = 0.75;

/// Cells a side the fill is averaged into before its blur, which then
/// leaves nothing finer than a cell to keep.
#[cfg(any(windows, target_os = "linux", test))]
const FILL_CELLS: usize = 32;

/// `picture`, premultiplied RGBA `width` × `height` and at most `side` a
/// side ([`cover_size`]), whole and centred on a `side` × `side` tile over
/// a blurred, enlarged copy of itself.
#[cfg(any(windows, target_os = "linux", test))]
pub fn framed_cover(picture: &[u8], width: u32, height: u32, side: u32) -> Vec<u8> {
    let (width, height, side) = (width as usize, height as usize, side as usize);
    let cells = FILL_CELLS.min(side).max(1);
    let span = side as f32 / cells as f32;
    let scale = side as f32 / width.min(height).max(1) as f32 * FILL_SCALE;
    let pixel = |x: usize, y: usize| -> [f32; 4] {
        let at = (y * width + x) * 4;
        std::array::from_fn(|i| f32::from(picture[at + i]))
    };
    // The picture's pixels under cell `cell`, along a side `length` long.
    let under = |cell: usize, length: usize| {
        let offset = (side as f32 - length as f32 * scale) / 2.0;
        let from = ((cell as f32 * span - offset) / scale).floor().max(0.0) as usize;
        let from = from.min(length - 1);
        let to = (((cell + 1) as f32 * span - offset) / scale).ceil() as usize;
        from..to.clamp(from + 1, length)
    };
    let mut grid = vec![[0.0f32; 4]; cells * cells];
    for row in 0..cells {
        let ys = under(row, height);
        for column in 0..cells {
            let xs = under(column, width);
            let mut sum = [0.0; 4];
            for y in ys.clone() {
                for x in xs.clone() {
                    for (total, value) in sum.iter_mut().zip(pixel(x, y)) {
                        *total += value;
                    }
                }
            }
            let count = (ys.len() * xs.len()) as f32;
            grid[row * cells + column] = sum.map(|total| total / count);
        }
    }
    let grid = blurred(&grid, cells, FILL_BLUR * cells as f32);
    let saturated: Vec<[f32; 4]> = grid.iter().map(|cell| saturate(*cell)).collect();
    let fill = |x: usize, y: usize| -> [f32; 4] {
        let at = |position: usize| {
            let cell = ((position as f32 + 0.5) / span - 0.5).clamp(0.0, (cells - 1) as f32);
            let low = cell.floor() as usize;
            (low, (low + 1).min(cells - 1), cell - low as f32)
        };
        let ((left, right, across), (top, bottom, down)) = (at(x), at(y));
        let mix =
            |a: [f32; 4], b: [f32; 4], t: f32| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
        let upper = mix(
            saturated[top * cells + left],
            saturated[top * cells + right],
            across,
        );
        let lower = mix(
            saturated[bottom * cells + left],
            saturated[bottom * cells + right],
            across,
        );
        mix(upper, lower, down).map(|value| value * FILL_OPACITY)
    };
    let (left, top) = (
        side.saturating_sub(width) / 2,
        side.saturating_sub(height) / 2,
    );
    let mut tile = vec![0u8; side * side * 4];
    for (index, out) in tile.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (index % side, index / side);
        let back = fill(x, y);
        let front = if (left..left + width).contains(&x) && (top..top + height).contains(&y) {
            pixel(x - left, y - top)
        } else {
            [0.0; 4]
        };
        let through = 1.0 - front[3] / 255.0;
        *out =
            std::array::from_fn(|i| (front[i] + back[i] * through).round().clamp(0.0, 255.0) as u8);
    }
    tile
}

/// `grid`, `cells` a side, through a Gaussian blur of `sigma` cells, its
/// edge cells repeated outward.
#[cfg(any(windows, target_os = "linux", test))]
fn blurred(grid: &[[f32; 4]], cells: usize, sigma: f32) -> Vec<[f32; 4]> {
    let reach = (sigma * 3.0).ceil() as isize;
    let weights: Vec<f32> = (-reach..=reach)
        .map(|step| (-(step * step) as f32 / (2.0 * sigma * sigma)).exp())
        .collect();
    let total: f32 = weights.iter().sum();
    let pass = |source: &[[f32; 4]], across: bool| -> Vec<[f32; 4]> {
        let mut out = vec![[0.0; 4]; cells * cells];
        for row in 0..cells {
            for column in 0..cells {
                let mut sum = [0.0; 4];
                for (step, weight) in (-reach..=reach).zip(&weights) {
                    let along =
                        |at: usize| (at as isize + step).clamp(0, cells as isize - 1) as usize;
                    let cell = if across {
                        source[row * cells + along(column)]
                    } else {
                        source[along(row) * cells + column]
                    };
                    for (total, value) in sum.iter_mut().zip(cell) {
                        *total += value * weight;
                    }
                }
                out[row * cells + column] = sum.map(|value| value / total);
            }
        }
        out
    };
    pass(&pass(grid, true), false)
}

/// A premultiplied colour saturated [`FILL_SATURATION`] times, by the
/// matrix CSS's `saturate()` uses.
#[cfg(any(windows, target_os = "linux", test))]
fn saturate([red, green, blue, alpha]: [f32; 4]) -> [f32; 4] {
    let s = FILL_SATURATION;
    let mixed = |[r, g, b]: [f32; 3]| (r * red + g * green + b * blue).clamp(0.0, alpha);
    let (r, g, b) = (0.213, 0.715, 0.072);
    [
        mixed([r + (1.0 - r) * s, g - g * s, b - b * s]),
        mixed([r - r * s, g + (1.0 - g) * s, b - b * s]),
        mixed([r - r * s, g - g * s, b + (1.0 - b) * s]),
        alpha,
    ]
}

/// Artwork kept for at most this many tracks: 8 covers of 640 px a side
/// stay under 14 MB.
#[cfg(any(windows, target_os = "linux", test))]
const ARTWORK_CACHE: usize = 8;

/// The card's artwork, made once per track by key. A failed attempt isn't
/// kept, so the next reading tries again; only a track's first failure is
/// handed back to be logged.
#[derive(Default)]
#[cfg(any(windows, target_os = "linux", test))]
pub struct ArtworkCache {
    made: HashMap<String, Option<CardArtwork>>,
    failed: HashSet<String>,
}

#[cfg(any(windows, target_os = "linux", test))]
impl ArtworkCache {
    /// What was made for `key`, if an attempt worked.
    pub fn get(&self, key: &str) -> Option<Option<CardArtwork>> {
        self.made.get(key).cloned()
    }

    /// Whether the last attempt for `key` failed.
    pub fn failed(&self, key: &str) -> bool {
        self.failed.contains(key)
    }

    /// Takes an attempt for `key`: the artwork, and the error when it is
    /// the track's first.
    pub fn keep<E>(
        &mut self,
        key: &str,
        attempt: Result<Option<CardArtwork>, E>,
    ) -> (Option<CardArtwork>, Option<E>) {
        match attempt {
            Ok(artwork) => {
                if self.made.len() >= ARTWORK_CACHE {
                    self.made.clear();
                }
                self.failed.remove(key);
                self.made.insert(key.to_owned(), artwork.clone());
                (artwork, None)
            }
            Err(error) => {
                if self.failed.len() >= ARTWORK_CACHE {
                    self.failed.clear();
                }
                let first = self.failed.insert(key.to_owned());
                (None, first.then_some(error))
            }
        }
    }
}

/// What the card shows of a session.
#[derive(Clone, Debug)]
pub struct CardTrack {
    /// The app's user model ID, as the session reports it.
    pub app_id: String,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub artwork: Option<CardArtwork>,
    /// The cover's read or decode failed, so none is on its way.
    pub cover_failed: bool,
    pub modes: PlayModes,
    /// Where the song stands; `None` when the player reports no position.
    pub timeline: Option<Timeline>,
}

/// Leaves `timeline` out: it moves on all the time, as on the Mac.
impl PartialEq for CardTrack {
    fn eq(&self, other: &CardTrack) -> bool {
        self.app_id == other.app_id
            && self.title == other.title
            && self.artist == other.artist
            && self.playing == other.playing
            && self.artwork == other.artwork
            && self.cover_failed == other.cover_failed
            && self.modes == other.modes
    }
}

impl Eq for CardTrack {}

impl CardTrack {
    /// How far into the song the player is at `now`.
    pub fn elapsed_at(&self, now: Instant) -> Option<Duration> {
        let timeline = self.timeline?;
        Some(if self.playing {
            timeline.elapsed + now.saturating_duration_since(timeline.at)
        } else {
            timeline.elapsed
        })
    }

    /// The line under the title: the artist, or the app when the session
    /// names no artist, as on the Mac.
    pub fn subtitle(&self) -> String {
        if !self.artist.trim().is_empty() {
            return self.artist.clone();
        }
        app_name(&self.app_id)
    }
}

/// An app's name from its session's user model ID: the executable's name
/// without `.exe` (`Spotify.exe`), the last part of a path, or a packaged
/// app's own name after `!`; or from an MPRIS player's bus name, the part
/// after the MPRIS prefix (`org.mpris.MediaPlayer2.vlc`).
pub fn app_name(app_id: &str) -> String {
    let last = match app_id.strip_prefix(MPRIS_PREFIX) {
        Some(player) => player.split('.').next().unwrap_or(player),
        None => app_id.rsplit(['\\', '/', '!']).next().unwrap_or(app_id),
    };
    let stem = match last.len().checked_sub(4) {
        Some(cut) if last.is_char_boundary(cut) && last[cut..].eq_ignore_ascii_case(".exe") => {
            &last[..cut]
        }
        _ => last,
    };
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The bus name prefix of every MPRIS media player.
pub const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";

/// The system's media sessions, as the card reads and drives them.
pub trait MediaControls {
    /// Reads the sessions from now on for `source`, or stops (`None`). A
    /// reading made for an earlier source is dropped.
    fn follow(&mut self, source: Option<CardSource>);

    /// The newest reading since the last call, if one was made: the track
    /// that counts, or `None` when no session does.
    fn take_reading(&mut self) -> Option<Option<CardTrack>>;

    /// Has `wake` called, on any thread, whenever a reading is ready to
    /// take, so the card can show it before the window's next poll.
    fn on_reading(&mut self, _wake: std::sync::Arc<dyn Fn() + Send + Sync>) {}

    /// Sends `command` to the session that counts, then reads again soon.
    fn send(&mut self, command: Transport);
}

/// The longest the shown song stays up for the next one's cover: the Mac's
/// cover fetch timeout (`ArtFetches.timeout`), which its hold and slide share.
pub const ART_HOLD: Duration = Duration::from_secs(4);

/// How long the shown song stays up while no session counts. Spotify drops
/// its session for about 1 s when it rewrites a title (Windows debug log,
/// 2026-11-16); 3 s also covers a listing that waits its 1 s `APP_WAIT` on
/// an app.
pub const GAP_GRACE: Duration = Duration::from_secs(3);

/// Whether `next` is another song from the player `shown` came from,
/// with its cover still to come while `shown` has one.
fn waits_for_cover(shown: &CardTrack, next: &CardTrack) -> bool {
    shown.artwork.is_some()
        && next.artwork.is_none()
        && !next.cover_failed
        && shown.app_id == next.app_id
        && (shown.title != next.title || shown.artist != next.artist)
}

pub fn same_song(a: &CardTrack, b: &CardTrack) -> bool {
    a.app_id == b.app_id && a.title == b.title && a.artist == b.artist
}

/// The card's state between the windows and the sessions.
#[derive(Default)]
pub struct NowPlayingCard {
    controls: Option<Box<dyn MediaControls>>,
    /// What the sessions are read for; `None` while they aren't.
    following: Option<CardSource>,
    track: Option<CardTrack>,
    /// The next song kept back while its cover loads, and since when.
    held: Option<(CardTrack, Instant)>,
    /// The latest Next or Previous press, which a cover hold counts from.
    skipped_at: Option<Instant>,
    /// Since when no session counts while the card still shows.
    gap_since: Option<Instant>,
    /// The song before's timeline, while the reading still has it.
    stale: Option<RawTimeline>,
}

impl NowPlayingCard {
    pub fn set_controls(&mut self, controls: Box<dyn MediaControls>) {
        self.controls = Some(controls);
        self.following = None;
    }

    /// Follows the chosen `source` while the main window `shows`, and takes
    /// the newest reading. Returns whether the card changed.
    pub fn sync(&mut self, source: Option<CardSource>, shows: bool) -> bool {
        self.sync_at(source, shows, Instant::now())
    }

    fn sync_at(&mut self, source: Option<CardSource>, shows: bool, now: Instant) -> bool {
        let Some(controls) = self.controls.as_mut() else {
            return false;
        };
        let following = if shows { source.clone() } else { None };
        if following != self.following {
            controls.follow(following.clone());
            self.following = following;
        }
        let held = self.held.take();
        let mut next = held
            .as_ref()
            .map(|(song, _)| song.clone())
            .or(self.track.clone());
        if source.is_none() {
            next = None;
        }
        match controls.take_reading() {
            Some(None) if source.is_some() && self.track.is_some() => {
                self.gap_since.get_or_insert(now);
            }
            Some(reading) => {
                next = reading;
                self.gap_since = None;
            }
            None => {}
        }
        if let Some(since) = self.gap_since
            && (source.is_none() || now.duration_since(since) >= GAP_GRACE)
        {
            next = None;
            self.gap_since = None;
        }
        if let (Some(shown), Some(song)) = (&self.track, &next)
            && waits_for_cover(shown, song)
        {
            let since = held
                .filter(|(kept, _)| same_song(kept, song))
                .map_or(now, |(_, since)| since);
            let since = self
                .skipped_at
                .filter(|at| now.saturating_duration_since(*at) <= PRESS_WINDOW)
                .map_or(since, |at| since.min(at));
            if self.gap_since.is_some() || now.duration_since(since) < ART_HOLD {
                self.held = Some((song.clone(), since));
                return false;
            }
        }
        if let Some(song) = next.as_mut() {
            if let Some(shown) = self.track.as_ref().filter(|shown| !same_song(shown, song)) {
                self.stale = shown.timeline.map(|timeline| timeline.raw).or(self.stale);
            }
            if let Some(raw) = song.timeline.map(|timeline| timeline.raw) {
                if self.stale.is_some_and(|stale| same_place(stale, raw)) {
                    song.timeline = None;
                } else {
                    self.stale = None;
                }
            }
        }
        if next == self.track {
            if let (Some(shown), Some(song)) = (self.track.as_mut(), next) {
                shown.timeline = song.timeline;
            }
            return false;
        }
        self.track = next;
        true
    }

    /// How long the shown song still waits for the next one's cover.
    pub fn art_hold_left(&self) -> Option<Duration> {
        self.held
            .as_ref()
            .map(|(_, since)| ART_HOLD.saturating_sub(since.elapsed()))
    }

    /// Whether the card shows a song while no session counts.
    pub fn in_gap(&self) -> bool {
        self.gap_since.is_some()
    }

    /// The track the card shows; `None` while the card is hidden.
    pub fn track(&self) -> Option<&CardTrack> {
        self.track.as_ref()
    }

    /// One of the card's buttons was used. Nothing happens while the card
    /// is hidden.
    pub fn send(&mut self, command: Transport) {
        self.send_at(command, Instant::now());
    }

    fn send_at(&mut self, command: Transport, now: Instant) {
        if self.track.is_none() {
            return;
        }
        if matches!(command, Transport::Next | Transport::Previous) {
            self.skipped_at = Some(now);
        }
        if let Some(controls) = self.controls.as_mut() {
            controls.send(command);
        }
    }
}

#[cfg(test)]
pub mod fake {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Default)]
    pub struct FakeState {
        pub following: Option<CardSource>,
        /// Every follow call, in order.
        pub follows: Vec<Option<CardSource>>,
        pub reading: Option<Option<CardTrack>>,
        pub sent: Vec<Transport>,
    }

    /// Media sessions the test sets; clones share them.
    #[derive(Clone, Default)]
    pub struct FakeControls(pub Rc<RefCell<FakeState>>);

    impl FakeControls {
        pub fn controls(&self) -> Box<dyn MediaControls> {
            Box::new(self.clone())
        }

        /// The next reading finds `track`.
        pub fn read(&self, track: Option<CardTrack>) {
            self.0.borrow_mut().reading = Some(track);
        }

        pub fn following(&self) -> Option<CardSource> {
            self.0.borrow().following.clone()
        }

        pub fn sent(&self) -> Vec<Transport> {
            self.0.borrow().sent.clone()
        }
    }

    impl MediaControls for FakeControls {
        fn follow(&mut self, source: Option<CardSource>) {
            let mut state = self.0.borrow_mut();
            state.follows.push(source.clone());
            state.following = source;
        }

        fn take_reading(&mut self) -> Option<Option<CardTrack>> {
            self.0.borrow_mut().reading.take()
        }

        fn send(&mut self, command: Transport) {
            self.0.borrow_mut().sent.push(command);
        }
    }

    pub fn track(app_id: &str, title: &str, artist: &str, playing: bool) -> CardTrack {
        CardTrack {
            app_id: app_id.into(),
            title: title.into(),
            artist: artist.into(),
            playing,
            artwork: None,
            cover_failed: false,
            modes: PlayModes::default(),
            timeline: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{FakeControls, track};
    use super::*;
    use crate::ui_model::{Backend, MockBackend};

    fn card(fake: &FakeControls) -> NowPlayingCard {
        let mut card = NowPlayingCard::default();
        card.set_controls(fake.controls());
        card
    }

    #[test]
    fn repeat_goes_off_all_one_and_a_mode_shows_only_when_the_session_takes_it() {
        assert_eq!(
            [Repeat::Off, Repeat::All, Repeat::One].map(Repeat::next),
            [Repeat::All, Repeat::One, Repeat::Off]
        );
        let modes = |shuffle, repeat| PlayModes { shuffle, repeat };
        assert_eq!(
            PlayModes::read(true, Some(true), true, Some(2)),
            modes(Some(true), Some(Repeat::All))
        );
        assert_eq!(
            PlayModes::read(true, Some(false), true, Some(1)),
            modes(Some(false), Some(Repeat::One))
        );
        assert_eq!(
            PlayModes::read(true, Some(false), true, Some(0)),
            modes(Some(false), Some(Repeat::Off))
        );
        assert_eq!(
            PlayModes::read(false, Some(true), false, Some(2)),
            PlayModes::default(),
            "a session that doesn't take them"
        );
        assert_eq!(
            PlayModes::read(true, None, true, None),
            PlayModes::default(),
            "a state the session doesn't report is never assumed"
        );
    }

    fn player() -> Option<CardSource> {
        Some(CardSource::App {
            executable: "player.exe".into(),
            pid: Some(2000),
        })
    }

    #[test]
    fn the_cards_source_follows_the_chosen_source() {
        let mut state = MockBackend::new().snapshot();
        let mut source = |id: &str| {
            state.source_id = id.into();
            CardSource::of(&state)
        };
        assert_eq!(source("system"), Some(CardSource::AnyApp));
        assert_eq!(source("app:2000:player.exe"), player());
        assert_eq!(
            source("mix:only:player.exe,browser.exe"),
            Some(CardSource::Mix {
                executables: vec!["player.exe".into(), "browser.exe".into()],
                except: false,
            })
        );
        assert_eq!(
            source("mix:except:game.exe"),
            Some(CardSource::Mix {
                executables: vec!["game.exe".into()],
                except: true,
            })
        );
        assert_eq!(source("input:{0.0.1.00000000}.{mic}"), None);
    }

    #[test]
    fn the_card_shows_the_sessions_track_and_follows_its_changes() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        assert!(!card.sync(Some(CardSource::AnyApp), true));
        assert_eq!(fake.following(), Some(CardSource::AnyApp));
        assert_eq!(card.track(), None);

        fake.read(Some(track("Spotify.exe", "Song", "Band", true)));
        assert!(card.sync(Some(CardSource::AnyApp), true));
        let shown = card.track().expect("the card shows");
        assert_eq!(
            (shown.title.as_str(), shown.subtitle()),
            ("Song", "Band".into())
        );
        assert!(shown.playing);

        assert!(!card.sync(Some(CardSource::AnyApp), true), "no new reading");
        fake.read(Some(track("Spotify.exe", "Song", "Band", true)));
        assert!(!card.sync(Some(CardSource::AnyApp), true), "the same track");

        fake.read(Some(track("Spotify.exe", "Song", "Band", false)));
        assert!(card.sync(Some(CardSource::AnyApp), true));
        assert!(!card.track().unwrap().playing, "paused");
    }

    fn with_cover(mut track: CardTrack) -> CardTrack {
        track.artwork = Some(CardArtwork::new(1, vec![0u8; 4]));
        track
    }

    /// The Mac's `ArtHold`: the shown song, cover, title and artist stay up
    /// together while the next song from the same player has no cover yet,
    /// then the next shows with its cover at once.
    // covers: S459
    #[test]
    fn the_shown_song_stays_while_the_next_ones_cover_loads() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let source = || Some(CardSource::AnyApp);
        fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
        assert!(card.sync(source(), true));

        fake.read(Some(track("Spotify.exe", "Two", "Band", true)));
        assert!(!card.sync(source(), true), "the old song stays");
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("One"));

        fake.read(Some(with_cover(track("Spotify.exe", "Two", "Band", true))));
        assert!(card.sync(source(), true));
        let shown = card.track().expect("the card shows");
        assert_eq!(shown.title, "Two");
        assert!(shown.artwork.is_some());

        fake.read(Some(track("Music.exe", "Three", "Band", true)));
        assert!(card.sync(source(), true), "another player shows at once");
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("Three"));
    }

    /// A cover still loading 4 s after the hold began gives way: the next
    /// song shows without it.
    // covers: S459
    #[test]
    fn a_cover_still_loading_after_4_s_gives_way() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let source = || Some(CardSource::AnyApp);
        let start = Instant::now();
        fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
        assert!(card.sync_at(source(), true, start));
        fake.read(Some(track("Spotify.exe", "Two", "Band", true)));
        assert!(!card.sync_at(source(), true, start));
        fake.read(Some(track("Spotify.exe", "Two", "Band", false)));
        let almost = start + ART_HOLD - Duration::from_millis(1);
        assert!(
            !card.sync_at(source(), true, almost),
            "a pause keeps the clock"
        );
        assert!(card.sync_at(source(), true, start + ART_HOLD));
        let shown = card.track().expect("the card shows");
        assert_eq!((shown.title.as_str(), shown.playing), ("Two", false));
        assert!(shown.artwork.is_none());
        assert_eq!(card.art_hold_left(), None);
    }

    /// A Next or Previous press starts the wait, so the next song shows
    /// 4 s after the press at most, with or without its cover.
    // covers: S463
    #[test]
    fn a_cover_hold_ends_4_s_after_a_next_press() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let source = || Some(CardSource::AnyApp);
        let start = Instant::now();
        fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
        assert!(card.sync_at(source(), true, start));
        card.send_at(Transport::Next, start);
        let later = start + Duration::from_secs(1);
        fake.read(Some(track("Spotify.exe", "Two", "Band", true)));
        assert!(!card.sync_at(source(), true, later));
        assert!(!card.sync_at(source(), true, start + ART_HOLD - Duration::from_millis(1)));
        assert!(card.sync_at(source(), true, start + ART_HOLD));
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("Two"));

        card.send_at(Transport::PlayPause, start + Duration::from_secs(6));
        fake.read(Some(with_cover(track("Spotify.exe", "Two", "Band", true))));
        assert!(card.sync_at(source(), true, start + Duration::from_secs(6)));
        fake.read(Some(track("Spotify.exe", "Three", "Band", true)));
        let held = start + Duration::from_secs(7);
        assert!(
            !card.sync_at(source(), true, held),
            "Play/Pause starts no wait"
        );
        assert!(!card.sync_at(source(), true, held + Duration::from_millis(3900)));
    }

    /// A player may report the previous song's position for a moment after
    /// Next; Previous then still goes back to that song, so the card slides.
    // covers: S463
    #[test]
    fn previous_right_after_next_slides_while_the_old_position_lingers() {
        use crate::audio::now_playing::{RawTimeline, Timeline};
        use crate::track_slide::{Direction, Place, TrackSlide};
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let mut slide = TrackSlide::new(Place::Window);
        let source = || Some(CardSource::AnyApp);
        let start = Instant::now();
        let at = |s: f64| start + Duration::from_secs_f64(s);
        let second = 10_000_000;
        let raw = RawTimeline {
            start: 0,
            end: 300 * second,
            position: 220 * second,
            updated: 0,
        };
        let timed = |title: &str| CardTrack {
            timeline: Timeline::read(raw, 0, start),
            ..track("Spotify.exe", title, "Band", true)
        };
        fake.read(Some(timed("One")));
        assert!(card.sync_at(source(), true, start));
        card.send_at(Transport::Next, start);
        fake.read(Some(timed("Two")));
        assert!(card.sync_at(source(), true, at(0.5)));
        let elapsed = card.track().and_then(|track| track.elapsed_at(at(1.5)));
        slide.press(Some(Direction::Previous), true, false, elapsed, at(1.5));
        assert!(slide.look(at(2.0)).1, "the card waits for the song before");
    }

    /// The Mac's rule: a pressed card waits for the new cover up to the
    /// cover fetch's timeout, and the slide keeps the press's side.
    // covers: S459, S463
    #[test]
    fn a_cover_2_3_or_3_5_s_after_previous_holds_and_slides_from_the_left() {
        use crate::track_slide::{Direction, Place, TrackSlide};
        for seconds in [2.3, 3.5] {
            let fake = FakeControls::default();
            let mut card = card(&fake);
            let mut slide = TrackSlide::new(Place::Window);
            let source = || Some(CardSource::AnyApp);
            let start = Instant::now();
            let at = |s: f64| start + Duration::from_secs_f64(s);
            fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
            assert!(card.sync_at(source(), true, start));
            card.send_at(Transport::Previous, start);
            slide.press(Some(Direction::Previous), true, false, None, start);
            fake.read(Some(track("Spotify.exe", "Two", "Band", true)));
            assert!(!card.sync_at(source(), true, at(0.4)));
            assert!(
                !card.sync_at(source(), true, at(seconds - 0.01)),
                "{seconds} s: the old song still waits"
            );
            let old = card.track().cloned();
            fake.read(Some(with_cover(track("Spotify.exe", "Two", "Band", true))));
            assert!(card.sync_at(source(), true, at(seconds)));
            let shown = card.track().expect("the card shows");
            assert_eq!(shown.title, "Two");
            assert!(
                shown.artwork.is_some(),
                "{seconds} s: it comes with its cover"
            );
            assert!(slide.change(old.as_ref(), card.track(), true, false, at(seconds)));
            assert_eq!(slide.look(at(seconds)).0.side, -1.0, "{seconds} s");
        }
    }

    /// A cover that failed to come lets the next song show at once.
    // covers: S459
    #[test]
    fn a_failed_cover_shows_the_next_song_at_once() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let source = || Some(CardSource::AnyApp);
        let start = Instant::now();
        fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
        assert!(card.sync_at(source(), true, start));
        card.send_at(Transport::Next, start);
        let mut failed = track("Spotify.exe", "Two", "Band", true);
        failed.cover_failed = true;
        fake.read(Some(failed));
        assert!(card.sync_at(source(), true, start + Duration::from_millis(300)));
        let shown = card.track().expect("the card shows");
        assert_eq!(shown.title, "Two");
        assert!(shown.artwork.is_none());
        assert_eq!(card.art_hold_left(), None);
    }

    #[test]
    fn the_card_hides_3_s_into_a_gap_without_a_session_that_counts() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let start = Instant::now();
        let ms = Duration::from_millis;
        fake.read(Some(track("Spotify.exe", "Song", "Band", true)));
        card.sync_at(Some(CardSource::AnyApp), true, start);
        fake.read(None);
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start));
        fake.read(None);
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start + ms(1000)));
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start + ms(2999)));
        assert!(card.sync_at(Some(CardSource::AnyApp), true, start + ms(3000)));
        assert_eq!(card.track(), None);
    }

    /// A cover hold that runs out during a gap keeps the shown song, so the
    /// held one never slides in only for the gap to hide it.
    #[test]
    fn a_cover_hold_that_ends_in_a_session_gap_keeps_the_shown_song() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let source = || Some(CardSource::AnyApp);
        let start = Instant::now();
        let ms = Duration::from_millis;
        fake.read(Some(with_cover(track("Spotify.exe", "One", "Band", true))));
        card.sync_at(source(), true, start);
        card.send_at(Transport::Next, start);
        fake.read(Some(track("Spotify.exe", "Two", "Band", true)));
        assert!(!card.sync_at(source(), true, start));
        fake.read(None);
        assert!(!card.sync_at(source(), true, start + ms(1500)));
        assert!(!card.sync_at(source(), true, start + ART_HOLD));
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("One"));
        assert!(card.sync_at(source(), true, start + ms(4500)));
        assert_eq!(card.track(), None);
    }

    /// Spotify drops its session for about 1 s when it rewrites a title
    /// (Windows debug log, 2026-11-16), which hid and showed the card.
    #[test]
    fn a_session_gap_under_3_s_keeps_the_shown_song() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        let start = Instant::now();
        let ms = Duration::from_millis;
        let hurting = |title: &str| track("Spotify.exe", title, "SG Lewis", true);
        fake.read(Some(hurting("Hurting")));
        card.sync_at(Some(CardSource::AnyApp), true, start);
        fake.read(None);
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start + ms(10)));
        fake.read(Some(hurting("Hurting")));
        assert!(
            !card.sync_at(Some(CardSource::AnyApp), true, start + ms(1000)),
            "the same song came back"
        );

        fake.read(None);
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start + ms(5000)));
        assert!(!card.sync_at(Some(CardSource::AnyApp), true, start + ms(7900)));
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("Hurting"));
        fake.read(Some(hurting("Hurting (feat. AlunaGeorge)")));
        assert!(card.sync_at(Some(CardSource::AnyApp), true, start + ms(8000)));
        assert_eq!(
            card.track().map(|t| t.title.as_str()),
            Some("Hurting (feat. AlunaGeorge)")
        );
    }

    #[test]
    fn an_input_device_hides_the_card_at_once_and_reads_nothing() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        fake.read(Some(track("Spotify.exe", "Song", "Band", true)));
        card.sync(Some(CardSource::AnyApp), true);
        assert!(card.sync(None, true));
        assert_eq!(card.track(), None);
        assert_eq!(fake.following(), None);
    }

    #[test]
    fn sessions_are_read_only_while_the_window_shows_and_the_track_stays() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        card.sync(player(), false);
        assert_eq!(fake.0.borrow().follows, [], "never read while hidden");
        card.sync(player(), true);
        fake.read(Some(track("Player.exe", "Song", "", true)));
        card.sync(player(), true);

        assert!(!card.sync(player(), false));
        assert_eq!(fake.following(), None);
        assert_eq!(card.track().map(|t| t.title.as_str()), Some("Song"));
        card.sync(player(), true);
        assert_eq!(fake.following(), player());
    }

    #[test]
    fn the_buttons_drive_the_session_only_while_the_card_shows() {
        let fake = FakeControls::default();
        let mut card = card(&fake);
        card.sync(Some(CardSource::AnyApp), true);
        card.send(Transport::PlayPause);
        assert_eq!(fake.sent(), [], "no card, no button");

        fake.read(Some(track("Spotify.exe", "Song", "Band", true)));
        card.sync(Some(CardSource::AnyApp), true);
        card.send(Transport::Previous);
        card.send(Transport::PlayPause);
        card.send(Transport::Next);
        assert_eq!(
            fake.sent(),
            [Transport::Previous, Transport::PlayPause, Transport::Next]
        );
    }

    #[test]
    fn artwork_is_scaled_whole_into_the_square_tile() {
        assert_eq!(cover_size(600, 600, 96), (96, 96));
        assert_eq!(cover_size(300, 150, 96), (96, 48));
        assert_eq!(cover_size(100, 333, 96), (29, 96));
        assert_eq!(cover_size(56, 56, 96), (96, 96), "scaled up");
        assert_eq!(cover_size(0, 10, 96), (1, 96));
        assert_eq!(
            cover_size(1920, 1080, 252),
            (252, 142),
            "a 16:9 video, whole"
        );
        assert_eq!(
            cover_size(150, 83, 252),
            (252, 139),
            "a browser's thumbnail, whole"
        );
        assert_eq!(cover_region(4096, 1), (2046, 0, 4, 1));
        assert_eq!(
            cover_region(4095, 1),
            (2045, 0, 5, 1),
            "the centre stays put"
        );
        assert_eq!(cover_region(300, 150), (0, 0, 300, 150));
    }

    /// A 16:9 video and a browser's 150 × 83 thumbnail keep all four
    /// corners in the tile, with the fill above and below them.
    #[test]
    fn a_framed_cover_shows_the_whole_picture_on_its_fill() {
        for (source_width, source_height) in [(1920, 1080), (150, 83)] {
            let (width, height) = cover_size(source_width, source_height, 252);
            let mut picture = [0u8, 0, 255, 255].repeat((width * height) as usize);
            picture[..4].copy_from_slice(&[255, 0, 0, 255]);
            let last = picture.len() - 4;
            picture[last..].copy_from_slice(&[0, 255, 0, 255]);
            let tile = framed_cover(&picture, width, height, 252);
            assert_eq!(tile.len(), 252 * 252 * 4);
            let at = |x: u32, y: u32| {
                let index = ((y * 252 + x) * 4) as usize;
                &tile[index..index + 4]
            };
            let (left, top) = ((252 - width) / 2, (252 - height) / 2);
            assert_eq!(
                at(left, top),
                [255, 0, 0, 255],
                "{source_width} x {source_height}"
            );
            assert_eq!(at(left + width - 1, top + height - 1), [0, 255, 0, 255]);
            let fill = at(126, 0);
            assert_eq!(fill[3], 191, "the fill is 0.75 opaque");
            assert!(
                fill[2] > 150 && fill[0] < 40,
                "the fill is the picture's blue: {fill:?}"
            );
        }
    }

    /// Every cover is made at the widest tile's pixels, so an 83 px
    /// thumbnail is scaled up once, smoothly, before the window draws it.
    #[test]
    fn the_cards_artwork_is_made_at_the_widest_tiles_pixels() {
        assert_eq!(side_at(100), 252, "an 83 px thumbnail at 100 %");
        assert_eq!(side_at(150), 378);
        assert_eq!(side_at(300), ARTWORK_SIDE);
    }

    #[test]
    fn failed_artwork_is_tried_again_and_logged_once() {
        let art = CardArtwork::new(1, [1u8, 2, 3, 4]);
        let mut cache = ArtworkCache::default();
        assert_eq!(cache.keep("a", Err("busy")), (None, Some("busy")));
        assert_eq!(cache.get("a"), None, "a failure isn't kept");
        assert_eq!(cache.keep("a", Err("busy")), (None, None), "logged once");
        assert_eq!(
            cache.keep::<&str>("a", Ok(Some(art.clone()))),
            (Some(art.clone()), None)
        );
        assert_eq!(cache.get("a"), Some(Some(art)));
        assert_eq!(cache.keep::<&str>("b", Ok(None)), (None, None));
        assert_eq!(cache.get("b"), Some(None), "an empty image is kept");
    }

    #[test]
    fn without_an_artist_the_app_names_the_track() {
        let named = |app_id: &str| track(app_id, "Song", " ", true).subtitle();
        assert_eq!(named("Spotify.exe"), "Spotify");
        assert_eq!(named("chrome"), "Chrome");
        assert_eq!(named(r"C:\Apps\vlc.EXE"), "Vlc");
        assert_eq!(
            named("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
            "Spotify"
        );
        assert_eq!(named("org.mpris.MediaPlayer2.vlc"), "Vlc");
        assert_eq!(
            named("org.mpris.MediaPlayer2.firefox.instance_1_42"),
            "Firefox"
        );
        assert_eq!(named(""), "");
    }
}

#[cfg(test)]
mod cover_size_bound;
