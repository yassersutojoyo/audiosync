import Foundation
import CoreGraphics

// Small decisions behind the windows and the model the views render, kept
// free of AppKit so the logic tests can check them.

/// Whether a saved window frame can still be reached.
enum WindowPlacement {
    /// How much of a window must lie on one screen's visible area for the
    /// user to grab its title bar and pull it back.
    static let minimumVisible = CGSize(width: 120, height: 60)

    /// True when `frame` overlaps one of `screens` (their visible areas) by at
    /// least `minimumVisible`. A frame saved on a display that is gone, or
    /// pushed under the menu bar, fails and the window is centered instead.
    static func isReachable(_ frame: CGRect, screens: [CGRect]) -> Bool {
        screens.contains { screen in
            let overlap = screen.intersection(frame)
            return !overlap.isNull
                && overlap.width >= minimumVisible.width && overlap.height >= minimumVisible.height
        }
    }
}

/// A window's open motion: its content fades in while it drops `drop` and grows from `scale`,
/// anchored at its top; under Reduce Motion, a `fadeSeconds` fade alone.
enum WindowOpen {
    static let drop: CGFloat = 8
    static let scale: CGFloat = 0.97
    static let seconds: TimeInterval = 0.56
    static let fadeSeconds: TimeInterval = 0.15

    /// The layer transform the motion starts from. A layer transforms about its `position`, so the
    /// scale is shifted to hold the top centre of `frame` still; `flipped` when y runs down.
    static func start(frame: CGRect, position: CGPoint, flipped: Bool) -> CGAffineTransform {
        let top = CGPoint(x: frame.midX, y: flipped ? frame.minY : frame.maxY)
        return CGAffineTransform(a: scale, b: 0, c: 0, d: scale,
                                 tx: (1 - scale) * (top.x - position.x),
                                 ty: (1 - scale) * (top.y - position.y) + (flipped ? drop : -drop))
    }
}

/// How the main window's width splits between its two columns. The speaker
/// list widens first, to its full width, then the left column, from
/// `narrow` up to `wide`; past that the speaker list again.
enum MainColumns {
    /// Where the master volume slider's track ended in the 280 pt left
    /// column: 209.5 pt, measured on docs/images/main-window-light.png.
    static let narrow: CGFloat = 210
    static let wide: CGFloat = 280
    /// The speaker list's width in the widest window, 860 pt.
    static let speakerListFull: CGFloat = 524

    /// The left column's width in a window `width` points wide: the speaker list widens
    /// first, to its full width, then this column.
    static func left(window width: CGFloat) -> CGFloat {
        let room = width - 2 * BrandTokens.Spacing.windowMargin - BrandTokens.Spacing.columnGap
        return min(max(room - speakerListFull, narrow), wide)
    }

    /// An estimate, not measured: wider than the widest transport symbol, the 22 pt Play.
    static let transportButton: CGFloat = 26

    /// The gap between the Now Playing buttons, `modes` while Shuffle or
    /// Repeat shows.
    static func transportSpacing(modes: Bool) -> CGFloat { modes ? 12 : 28 }

    /// The space inside the hero, around the source and the Now Playing buttons.
    static let heroPadding: CGFloat = 14
    /// The space between the left column's edge and a row's icon, which its hover fill covers.
    static let rowInset: CGFloat = 8
    /// The hairline under the master volume, padded so the knob and the Presets icon both sit
    /// `cardGap` (12 pt) from it: at 10 pt each they sat 11 and 17 pt away, measured on the Mac.
    static let separatorPadding: (top: CGFloat, bottom: CGFloat) =
        (BrandTokens.Spacing.cardGap - 1, BrandTokens.Spacing.cardGap - 7)
}

/// The main window's motion: one ease-out for rows that move or open, a
/// fully damped spring for controls that show on hover, and a plain fade
/// instead of either under Reduce Motion.
enum MainMotion {
    static let rowMove: TimeInterval = 0.35
    static let control: TimeInterval = 0.44
    static let reducedFade: TimeInterval = 0.15
    /// The preset in use's name and the Equalizer row's curve fade over this (S264).
    static let nameFade: TimeInterval = 0.2
    /// The window's spring when the zoom button widens or narrows it.
    static let zoom: TimeInterval = 0.56
}

/// Where the zoom button takes the main window: from any narrower width
/// out to the widest, `MainColumns`' 860 pt, and from there back to the slim
/// 696 pt. The top edge and the height stay; a wider window moves left as
/// far as it must to stay on `visible`.
enum MainZoom {
    static let slim: CGFloat = 696
    static let wide: CGFloat = 860

    static func target(_ frame: CGRect, visible: CGRect) -> CGRect {
        var out = frame
        out.size.width = frame.width < wide - 0.5 ? wide : slim
        if out.maxX > visible.maxX { out.origin.x = visible.maxX - out.width }
        out.origin.x = max(out.origin.x, visible.minX)
        return out
    }
}

/// How much the Now Playing art moves, `env`, 0 when still. It follows the
/// meter level's rises above its own recent average, never the loudness, so
/// a long flat note calms it and silence stills it about 12 s later.
struct Tide: Equatable {
    static let onset: TimeInterval = 0.35
    static let rise: TimeInterval = 0.45
    static let fall: TimeInterval = 1.6
    static let tail: TimeInterval = 3
    static let average: TimeInterval = 1.4
    static let stopAt = 0.02
    /// Drive per second of a level 1.0 above its average.
    static let gain = 40.0

    private(set) var env = 0.0
    private var drive = 0.0
    private var mean = 0.0

    /// `level` is the meter's 0-to-1 reading, nil when nothing is captured.
    mutating func step(level: Double?, dt: TimeInterval) {
        let now = level ?? 0
        drive = min(1.2, drive * exp(-dt / Self.onset) + max(0, now - mean) * Self.gain * dt)
        mean += (now - mean) * (1 - exp(-dt / Self.average))
        let playing = now > Self.stopAt
        let tau = drive > env ? Self.rise : (playing ? Self.fall : Self.tail)
        env += (drive - env) * (1 - exp(-dt / tau))
        if env < (playing ? 0.004 : Self.stopAt) { env = 0 }
    }
}

/// Which of the Now Playing art's two motions shows: the bands' (`live` 1)
/// while captured sound drives it, else a slow breath (`live` 0). Sound held
/// `onset` seconds above `enter` turns it live, `settle` seconds below `leave`
/// turns it back, and it cross-fades over `blend` seconds, so a click, a
/// faint passage or a short gap doesn't flip it.
struct AmbientMode: Equatable {
    static let blend: TimeInterval = 0.5
    static let onset: TimeInterval = 0.5
    static let settle: TimeInterval = 0.3
    /// Band levels that start the bands' motion and keep it.
    static let enter = 0.1
    static let leave = 0.05
    private(set) var live = 0.0
    private var on = false
    private var held: TimeInterval = 0

    /// Whether the art may take the engine's peaks: only while streaming runs,
    /// and never from an input device, whose peaks belong to the input meter.
    static func follows(running: Bool, source: AudioSource) -> Bool {
        if case .input = source { return false }
        return running
    }

    /// `loudest` is the loudest band's level, 0 to 1.
    mutating func step(loudest: Double, dt: TimeInterval) {
        let sounding = loudest > (on ? Self.leave : Self.enter)
        held = sounding == on ? 0 : held + dt
        // 1e-9: ten 0.05 s steps sum to just under 0.5 s.
        if held >= (on ? Self.settle : Self.onset) - 1e-9 {
            on.toggle()
            held = 0
        }
        let target = on ? 1.0 : 0.0
        let move = dt / Self.blend
        live = abs(target - live) <= move + 1e-9 ? target : live + (target > live ? move : -move)
    }
}

/// The art's calm motion, its colour against the hero card, and how often it draws.
enum AmbientBreath {
    static let period: TimeInterval = 5
    /// In band level units, a quarter of the sound's widest.
    static let spread = 0.25
    static let opacity = 0.8
    static let minContrast = 3.0
    /// The hero card (primary at 5% over the window or panel) in each appearance.
    static let lightCard = BrandRGB(red: 0.9, green: 0.9, blue: 0.9)
    static let darkCard = BrandRGB(red: 0.2, green: 0.2, blue: 0.2)

    static func spread(at time: TimeInterval) -> Double {
        spread * (0.6 - 0.4 * cos(2 * .pi * time / period))
    }

    static func motion(env: Double, live: Double, breath: Double) -> Double {
        breath + live * max(0, env - breath)
    }

    /// A band at or below this keeps the whole resting swing while live.
    static let swayKept = 0.4

    /// How much of the resting swing a strand whose band is at `band` keeps:
    /// all of it up to `swayKept`, none at full level, so quiet music never
    /// moves less than the rest and a falling band never passes through a flat line.
    static func idle(live: Double, band: Double) -> Double {
        1 - live * min(1, max(0, band - swayKept) / (1 - swayKept))
    }

    /// The resting swing's reach each way, as a share of the slot's height: 37.5% peak to peak,
    /// the panel's 6 pt in 16 pt, and 8.25 pt in the main window's 22 pt (6 pt there read as "kurang tegas").
    static let sway = 0.1875
    static let waves: [(amplitude: Double, length: Double, offset: Double)] =
        [(7, 92, 0), (5, 61, 1.7), (3.2, 137, 3.1)]

    /// Strand `index`'s offset from the middle at `x` (0 to 1 across), before the
    /// taper, in a 22 pt slot drawn `slot` points high; `idle` is 1 at rest, 0 with the sound.
    static func lift(strand index: Int, x: Double, time: TimeInterval, spread: Double, idle: Double, slot: Double) -> Double {
        let wave = waves[index]
        let angle = 2 * .pi * 300 * x / wave.length + time * 2 * (1 + Double(index) * 0.35) + wave.offset
        // A third of a cycle apart, so the resting strands read as three lines.
        let swing = sin(2 * .pi * time / period + Double(index) * 2 * .pi / 3 + .pi * x)
        return wave.amplitude * spread * sin(angle) + Double(index - 1) * 2.2 * spread + idle * sway * 22 * swing
    }

    /// Opacity of the breath's contrasting line and of the sound's cover-coloured
    /// strands: the line cross-fades into the strands.
    static func layers(live: Double) -> (breath: Double, sound: Double) {
        (opacity * (1 - live), live)
    }

    static let taperFloor = 0.4
    static let edgeFade = 0.09

    /// How far a strand reaches at `x` (0 to 1 across): fully in the middle
    /// and `taperFloor` of it at the ends, so the strands never meet in a point.
    static func taper(x: Double) -> Double { taperFloor + (1 - taperFloor) * sin(.pi * x) }

    /// A strand's opacity at `x`: it fades out over the outer `edgeFade` of each side.
    static func edge(x: Double) -> Double { min(1, max(0, min(x, 1 - x) / edgeFade)) }

    static let restStroke = 1.6
    static let liveStroke = 2.0

    static func stroke(live: Double) -> Double { restStroke + (liveStroke - restStroke) * live }

    /// `color` as a live strand draws it: moved toward black on the light
    /// card or white on the dark one until it keeps `minContrast`.
    static func tone(_ color: BrandRGB, dark: Bool) -> BrandRGB {
        let card = dark ? darkCard : lightCard
        let far = dark ? BrandRGB(red: 1, green: 1, blue: 1) : BrandRGB(red: 0, green: 0, blue: 0)
        return (0...10).lazy.map { over(far, color, opacity: Double($0) / 10) }.first { contrast($0, card) >= minContrast } ?? far
    }

    /// Seconds between frames, nil for none.
    static func frameInterval(onScreen: Bool, reduceMotion: Bool, live: Double) -> TimeInterval? {
        guard onScreen, !reduceMotion else { return nil }
        return live > 0 ? 1.0 / 60 : 1.0 / 30
    }

    static func contrast(_ a: BrandRGB, _ b: BrandRGB) -> Double {
        func luminance(_ c: BrandRGB) -> Double {
            func linear(_ v: Double) -> Double { v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
            return 0.2126 * linear(c.red) + 0.7152 * linear(c.green) + 0.0722 * linear(c.blue)
        }
        let (x, y) = (luminance(a), luminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    static func over(_ color: BrandRGB, _ card: BrandRGB, opacity: Double) -> BrandRGB {
        BrandRGB(red: color.red * opacity + card.red * (1 - opacity),
                 green: color.green * opacity + card.green * (1 - opacity),
                 blue: color.blue * opacity + card.blue * (1 - opacity))
    }

    /// The cover colour that stands out most on the card, else the accent,
    /// else grey, so the line drawn at `opacity` keeps `minContrast`.
    static func line(cover: [BrandRGB], dark: Bool, opacity: Double) -> BrandRGB {
        let card = dark ? darkCard : lightCard
        let seen = { (color: BrandRGB) in contrast(over(color, card, opacity: opacity), card) }
        if let best = cover.max(by: { seen($0) < seen($1) }), seen(best) >= minContrast { return best }
        let accent = dark ? BrandTokens.Dark.tealText : BrandTokens.Light.tealText
        if seen(accent) >= minContrast { return accent }
        return dark ? BrandRGB(red: 0.85, green: 0.85, blue: 0.85) : BrandRGB(red: 0.2, green: 0.2, blue: 0.2)
    }
}

/// The art's time: the wall clock's, except that a gap between frames longer
/// than `maxStep` (the main thread busy, as while a session starts) counts as
/// `maxStep`, so the motion picks up where it stopped instead of jumping.
struct ArtClock {
    static let maxStep: TimeInterval = 0.1
    private var time: TimeInterval?
    private var last: TimeInterval?

    mutating func tick(_ now: TimeInterval) -> TimeInterval {
        let next = time.map { $0 + min(Self.maxStep, max(0, now - (last ?? now))) } ?? now
        time = next
        last = max(now, last ?? now)
        return next
    }
}

/// Another song in the same player slides its cover in from the side, Next
/// from the right and Previous from the left, while the old cover recedes in
/// place; a Next or Previous press starts the old cover receding while the new
/// song and its cover load (S463).
enum TrackSlide {
    enum Direction: Equatable { case next, previous }
    enum Place { case window, panel }
    enum Style: Equatable { case instant, fade, slide }
    enum MediaKey: Equatable {
        case playPause, next, previous
        var direction: Direction? { self == .next ? .next : self == .previous ? .previous : nil }
    }
    /// A Next or Previous press, or Play/Pause with no direction, from a button or a media key.
    struct Press: Equatable {
        let direction: Direction?
        let at: Date
        var restarts = false
    }

    /// Whether a press `elapsed` seconds into the song restarts it rather than changing songs.
    static func restarts(_ direction: Direction?, elapsed: TimeInterval?) -> Bool {
        direction == .previous && (elapsed ?? 0) > restartAfter
    }
    static let restartAfter: TimeInterval = 3

    /// A change this long after a press still counts as the press's: past `cap`, so the slide the cap starts is the press's.
    static let pressWindow: TimeInterval = ArtFetches.timeout + 1
    /// The longest wait from a press for the new song and its cover: the cover fetch's own timeout.
    static let cap: TimeInterval = ArtFetches.timeout
    /// The old cover's recede while it waits.
    static let recede: TimeInterval = 1.5
    /// A wait longer than `breatheAfter` pulses the receded cover's dim and opacity by `breatheDepth`, once per `breathePeriod`.
    static let breatheAfter: TimeInterval = 0.6
    static let breathePeriod: TimeInterval = 1.2
    static let breatheDepth = 0.05
    /// Reduce Motion's cross-fade, and an ignored press easing back.
    static let fadeDuration: TimeInterval = 0.15
    static let coverFade: TimeInterval = 0.25
    static let waitScale = 0.95
    static let recedeScale = 0.85
    static let waitDim = 0.15
    static let recedeDim = 0.3
    static let dimTo = 0.6
    static let textAway: Double = 10
    static let textFrom: Double = 16
    static let artistDelay: TimeInterval = 0.06
    typealias Curve = (x1: Double, y1: Double, x2: Double, y2: Double)
    static let waitCurve: Curve = (0.25, 0.6, 0.35, 1.0)
    static let slideCurve: Curve = (0.2, 0.8, 0.2, 1.0)
    static let settleCurve: Curve = (0, 0, 0.58, 1.0)

    /// The cubic Bezier `curve`'s value at `t`, 0 to 1 of its time.
    static func eased(_ curve: Curve, _ t: Double) -> Double {
        let t = min(1, max(0, t))
        func axis(_ a: Double, _ b: Double, _ s: Double) -> Double {
            3 * a * s * (1 - s) * (1 - s) + 3 * b * s * s * (1 - s) + s * s * s
        }
        var low = 0.0, high = 1.0
        for _ in 0..<40 {
            let mid = (low + high) / 2
            if axis(curve.x1, curve.x2, mid) < t { low = mid } else { high = mid }
        }
        return t == 0 ? 0 : t == 1 ? 1 : axis(curve.y1, curve.y2, (low + high) / 2)
    }

    /// The main window's travel is long, the panel's short.
    static func seconds(_ place: Place, reduceMotion: Bool) -> TimeInterval {
        reduceMotion ? fadeDuration : place == .window ? 0.56 : 0.42
    }

    static func style(onScreen: Bool, reduceMotion: Bool) -> Style {
        !onScreen ? .instant : reduceMotion ? .fade : .slide
    }

    static func direction(pressed: Direction?, secondsSincePress: TimeInterval) -> Direction? {
        guard (0...pressWindow).contains(secondsSincePress) else { return nil }
        return pressed
    }

    /// Another song in the same player, not the same one pausing or getting
    /// its cover, and not another app taking over.
    static func isSkip(_ old: NowPlayingMonitor.Track, _ new: NowPlayingMonitor.Track) -> Bool {
        old.bundleID == new.bundleID && (old.title, old.artist, old.album) != (new.title, new.artist, new.album)
    }

    enum Change: Equatable { case none, stop, slide, keep }

    /// What a change of the shown track does: another player ends the slide, the same song pausing or getting
    /// its cover changes nothing, and another song slides in, unless a slide runs: then that slide keeps its side
    /// and start, so the player's second reading of a song or a quick second skip doesn't slide in twice.
    /// A later reading of the same player id (Spotify's can change the album after the slide ended) is no change.
    static func change(from old: NowPlayingMonitor.Track?, to new: NowPlayingMonitor.Track?, sliding: Bool) -> Change {
        guard let old, let new, isSkip(old, new) else { return old?.bundleID != new?.bundleID ? .stop : .none }
        if !old.songID.isEmpty, old.songID == new.songID { return .none }
        return sliding ? .keep : .slide
    }

    /// A change with no press: back to the song played before the old one goes the other way from
    /// the `last` change, so Previous then Next back comes from the right; any other song is Next.
    static func guessed(_ new: NowPlayingMonitor.Track, playedBefore: NowPlayingMonitor.Track?,
                        last: Direction = .next) -> Direction {
        guard let before = playedBefore, before.bundleID == new.bundleID, !isSkip(before, new) else { return .next }
        return last == .next ? .previous : .next
    }

    /// How long the next song has waited for its cover (`ArtHold`): from a
    /// recent press when that came first, so the slide starts `cap` after it at most.
    static func waited(heldFor: TimeInterval, sincePress: TimeInterval?) -> TimeInterval {
        guard let sincePress, (0...pressWindow).contains(sincePress) else { return heldFor }
        return max(heldFor, sincePress)
    }

    static func waitFraction(after elapsed: TimeInterval) -> Double { eased(waitCurve, elapsed / recede) }

    /// A wait the player ignored, easing back from `reached`.
    static func settled(from reached: Double, after elapsed: TimeInterval) -> Double {
        reached * (1 - eased(settleCurve, elapsed / fadeDuration))
    }

    static func progress(after elapsed: TimeInterval, seconds: TimeInterval, fades: Bool) -> Double {
        fades ? min(1, max(0, elapsed / seconds)) : eased(slideCurve, elapsed / seconds)
    }

    /// The old cover `waited` into the wait and `slid` into the slide.
    static func oldCover(waited: Double, slid: Double, reduceMotion: Bool) -> (scale: Double, dim: Double, opacity: Double) {
        let scale = reduceMotion ? 1 : 1 - (1 - waitScale) * waited
        let dim = waitDim * waited
        return (scale + ((reduceMotion ? 1 : recedeScale) - scale) * slid, dim + (recedeDim - dim) * slid, 1 - slid)
    }

    /// The new cover's offset from its place: from just past the surface's
    /// right edge for Next, its left edge for Previous.
    static func incomingOffset(_ direction: Direction, slid: Double, coverMinX: Double, coverWidth: Double,
                               surfaceWidth: Double) -> Double {
        (direction == .next ? surfaceWidth - coverMinX : -(coverMinX + coverWidth)) * (1 - slid)
    }

    static func textOpacity(waited: Double) -> Double { 1 - (1 - dimTo) * waited }

    /// The old title or artist leaves over the slide's first half.
    static func textOut(after elapsed: TimeInterval, seconds: TimeInterval) -> Double {
        eased(slideCurve, elapsed / (seconds / 2))
    }

    static func textIn(after elapsed: TimeInterval, seconds: TimeInterval, delay: TimeInterval) -> Double {
        eased(slideCurve, (elapsed - delay) / seconds)
    }

    /// The media key a system-defined event (aux-button subtype 8) carries as
    /// it goes down; nil for every other key and for a held key's repeats.
    /// data1 holds the NX key type in its high 16 bits, the key state in bits
    /// 8-15 (0xA for down) and the repeat flag in bit 0.
    static func mediaKeyDown(subtype: Int16, data1: Int) -> MediaKey? {
        guard subtype == 8, (data1 & 0xFF00) >> 8 == 0x0A, data1 & 1 == 0 else { return nil }
        switch (data1 & 0xFFFF_0000) >> 16 {
        case 16: return .playPause      // NX_KEYTYPE_PLAY
        case 17, 19: return .next       // NX_KEYTYPE_NEXT, NX_KEYTYPE_FAST
        case 18, 20: return .previous   // NX_KEYTYPE_PREVIOUS, NX_KEYTYPE_REWIND
        default: return nil
        }
    }

    /// The same song getting the cover it went up without.
    static func coverArrived(_ old: NowPlayingMonitor.Track?, _ new: NowPlayingMonitor.Track?) -> Bool {
        guard let old, let new, old.artwork == nil, new.artwork != nil else { return false }
        return old.bundleID == new.bundleID && (old.title, old.artist, old.album) == (new.title, new.artist, new.album)
    }
}

/// Play/Pause's icon changing: the old symbol shrinks and fades, then the new
/// one grows in with a slight overshoot (S466).
enum PlayPauseMorph {
    static let outSeconds: TimeInterval = 0.1
    static let inSeconds: TimeInterval = 0.16
    static let outScale = 0.6

    static func seconds(reduceMotion: Bool) -> TimeInterval { reduceMotion ? 0 : outSeconds + inSeconds }

    /// The icon `elapsed` after the change; nil is at rest.
    static func look(after elapsed: TimeInterval?) -> (showsOld: Bool, scale: Double, opacity: Double) {
        guard let elapsed, elapsed < outSeconds + inSeconds else { return (false, 1, 1) }
        if elapsed < outSeconds {
            let t = max(0, elapsed) / outSeconds
            return (true, 1 - (1 - outScale) * t, 1 - t)
        }
        let t = (elapsed - outSeconds) / inSeconds
        // Ease-out-back, 1 + 2.70158 (t - 1)^3 + 1.70158 (t - 1)^2 expanded, so it starts at exactly 0.
        let back = t * (2.70158 * t * t - 6.40316 * t + 4.70158)
        return (false, outScale + (1 - outScale) * back, t)
    }
}

/// Both Now Playing views keep the old song, cover and title together, while
/// the next song from the same player waits for its cover, so the cover never
/// blanks between two songs; a track known to have none shows at once.
enum ArtHold {
    enum Decision: Equatable { case show, hold }
    static let limit: TimeInterval = ArtFetches.timeout

    static func decide(shown: NowPlayingMonitor.Track?, next: NowPlayingMonitor.Track?,
                       heldFor: TimeInterval) -> Decision {
        guard let shown, let next, shown.artwork != nil, next.artwork == nil, next.artPending,
              TrackSlide.isSkip(shown, next), heldFor < limit else { return .show }
        return .hold
    }

    /// A cover fetch that gave no picture: `current`, when it is still that song, shows its placeholder now.
    static func gaveUp(_ current: NowPlayingMonitor.Track?, on fetched: NowPlayingMonitor.Track) -> NowPlayingMonitor.Track? {
        guard var given = current, given.artwork == nil, given.artPending, given.bundleID == fetched.bundleID,
              given.title == fetched.title, given.album == fetched.album else { return nil }
        given.artPending = false
        return given
    }

    /// A reading that started before the cover came in must not take it away again.
    static func keepingArt(of last: NowPlayingMonitor.Track?, in next: NowPlayingMonitor.Track) -> NowPlayingMonitor.Track {
        guard next.artwork == nil, let last, let art = last.artwork, last.bundleID == next.bundleID,
              (last.title, last.artist, last.album) == (next.title, next.artist, next.album) else { return next }
        var kept = next
        kept.artwork = art
        kept.artPending = false
        return kept
    }
}

/// Each live strand follows one band of the captured sound, bass, mid and
/// treble, as an equalizer's bars do: up at once, down slowly.
enum AmbientBands {
    /// Seconds between band reads while the art shows.
    static let poll: TimeInterval = 1.0 / 30
    static let attack: TimeInterval = 0.025
    static let release: TimeInterval = 0.2
    /// The quietest band peak that moves a strand, in dBFS.
    static let floorDb = -60.0

    /// A band's peak (1 is full scale) on a dB scale from `floorDb` to 0 dBFS.
    static func level(peak: Float) -> Double {
        guard peak.isFinite, peak > 0 else { return 0 }
        return min(1, max(0, (20 * log10(Double(peak)) - floorDb) / -floorDb))
    }

    /// A band's peak in dBFS, for the debug log.
    static func dbfs(peak: Float) -> Double {
        guard peak.isFinite, peak > 0 else { return floorDb }
        return max(floorDb, 20 * log10(Double(peak)))
    }

    /// `level` moved `dt` seconds toward `target`; below 0.001 it rests at 0.
    static func follow(_ level: Double, to target: Double, dt: TimeInterval) -> Double {
        let tau = target > level ? attack : release
        let next = level + (target - level) * (1 - exp(-dt / tau))
        return next < 0.001 ? 0 : next
    }
}

/// A title or name too long for its line scrolls: it rests at its start,
/// moves to its end at `speed`, rests there, moves back, and repeats.
enum Marquee {
    /// Points a second.
    static let speed: CGFloat = 30
    static let pause: TimeInterval = 2

    /// How far the title runs past its line; 0 when it fits, the line isn't
    /// laid out yet, or Reduce Motion is on, which cuts it with an ellipsis.
    static func overflow(text: CGFloat, line: CGFloat, reduceMotion: Bool) -> CGFloat {
        !reduceMotion && line > 0 && text > line ? text - line : 0
    }

    /// How far the title has moved left `elapsed` seconds after it showed.
    static func offset(elapsed: TimeInterval, overflow: CGFloat) -> CGFloat {
        let travel = TimeInterval(overflow / speed)
        let at = elapsed.truncatingRemainder(dividingBy: 2 * (pause + travel))
        if at < pause { return 0 }
        if at < pause + travel { return CGFloat(at - pause) * speed }
        if at < 2 * pause + travel { return overflow }
        return overflow - CGFloat(at - 2 * pause - travel) * speed
    }

    /// The trailing edge's fade.
    static let edgeFade: CGFloat = 4
    /// Longer at the leading edge: at the scroll end a sliver of the cut
    /// letter there read as a thin line beside the dot before the name.
    /// At 16 pt the first letter shown while scrolling sat well right of the artist's.
    static let leadingFade: CGFloat = 8

    /// How far each edge of the line fades at `offset`: only an edge that
    /// cuts a letter, so the start and the end of the title read in full.
    static func edges(offset: CGFloat, overflow: CGFloat) -> (leading: CGFloat, trailing: CGFloat) {
        guard overflow > 0 else { return (0, 0) }
        return (min(max(offset, 0), leadingFade), min(max(overflow - offset, 0), edgeFade))
    }

    /// The running title's mask over a line `width` wide: each stop's place
    /// (0 to 1 along the line) and opacity, fading over each edge's `fades` width.
    static func maskStops(fades: (leading: CGFloat, trailing: CGFloat), width: CGFloat) -> [(location: CGFloat, opacity: CGFloat)] {
        // Each fade within its half, so the stops stay in order on a very short line.
        let leading = min(fades.leading / width, 0.5)
        // Clear over the first quarter of the leading fade: a cut letter's sliver there still showed faintly on the ramp.
        return [(0, 0), (leading / 4, 0), (leading, 1), (1 - min(fades.trailing / width, 0.5), 1), (1, 0)]
    }
}

/// How a notice comes and goes in the main window.
enum NoticeMotion: Equatable {
    /// Its height opens from the top as it fades in, the columns below moving
    /// down with it, and closes the same way.
    case grow
    /// With Reduce Motion: a cross-fade, the columns moving at once.
    case fade

    static func of(reduceMotion: Bool) -> NoticeMotion { reduceMotion ? .fade : .grow }

    /// Seconds. The room opens over the first three quarters, 0.24 s, as the approved mockup does.
    var duration: TimeInterval { self == .grow ? 0.32 : 0.15 }

    /// How open a notice's room is at `progress` through its move, 0 shut to 1 open. A closing
    /// notice runs the same progress backwards, so it fades before its room starts to shut.
    static func room(_ progress: Double) -> Double { ease(min(progress / 0.75, 1)) }

    /// An opening notice's opacity at `progress`: in over 0.06-0.24 s, opaque as its room lands.
    static func opacity(_ progress: Double) -> Double { ease(min(max((progress - 0.1875) / 0.5625, 0), 1)) }

    /// A closing notice's opacity at `progress`, run backwards: out over the first half, from its first frame.
    static func fadeOut(_ progress: Double) -> Double { ease(max(progress * 2 - 1, 0)) }

    /// Speeds up over the first quarter, holds, slows over the last: a lower top speed than a
    /// smoothstep, so no 60 fps frame moves more than an eighth of the room.
    private static func ease(_ t: Double) -> Double {
        let speed = 4.0 / 3
        if t < 0.25 { return speed * t * t * 2 }
        if t > 0.75 { return 1 - speed * (1 - t) * (1 - t) * 2 }
        return speed * (t - 0.125)
    }

    /// The room at `progress` on this motion: Reduce Motion's fade opens and shuts it at once,
    /// a closing notice keeping its room until it has faded.
    func room(at progress: Double) -> Double { self == .grow ? Self.room(progress) : (progress > 0 ? 1 : 0) }

    func opacity(at progress: Double, closing: Bool = false) -> Double {
        self == .grow ? (closing ? Self.fadeOut(progress) : Self.opacity(progress)) : progress
    }
}

/// The main window's notices as laid out: the listed ones and those still closing, each on its
/// own linear progress from when it came or went. A notice leaves the model at once, so its room
/// comes from here; laid out from the model, the columns shut in one frame whatever animated it.
struct NoticeRoom<ID: Hashable>: Equatable {
    struct Slot: Equatable {
        let id: ID
        var closing: Bool
        var start: Date
    }

    private(set) var slots: [Slot]

    /// Already open, as the notices listed when the window opens are.
    init(_ ids: [ID]) { slots = ids.map { Slot(id: $0, closing: false, start: .distantPast) } }

    /// 0 shut to 1 open.
    static func progress(_ slot: Slot, at now: Date, duration: TimeInterval) -> Double {
        let run = duration > 0 ? min(max(now.timeIntervalSince(slot.start) / duration, 0), 1) : 1
        return slot.closing ? 1 - run : run
    }

    /// Opens what `ids` adds and closes what it drops, each from where it is, so a notice posted
    /// again while it closes turns back without a jump. A closing slot keeps its place.
    mutating func follow(_ ids: [ID], at now: Date, duration: TimeInterval) {
        let old = slots
        var next = ids.map { id -> Slot in
            guard let slot = old.first(where: { $0.id == id }) else { return Slot(id: id, closing: false, start: now) }
            guard slot.closing else { return slot }
            let progress = Self.progress(slot, at: now, duration: duration)
            return Slot(id: id, closing: false, start: now - progress * duration)
        }
        for (index, slot) in old.enumerated() where !ids.contains(slot.id) {
            let progress = Self.progress(slot, at: now, duration: duration)
            guard progress > 0 else { continue }
            let closing = slot.closing ? slot : Slot(id: slot.id, closing: true, start: now - (1 - progress) * duration)
            next.insert(closing, at: min(index, next.count))
        }
        slots = next
    }

    mutating func prune(at now: Date, duration: TimeInterval) {
        slots.removeAll { $0.closing && Self.progress($0, at: now, duration: duration) == 0 }
    }

    func moving(at now: Date, duration: TimeInterval) -> Bool {
        slots.contains {
            let progress = Self.progress($0, at: now, duration: duration)
            return $0.closing ? progress > 0 : progress < 1
        }
    }
}

/// What a click on the menu bar icon does to its panel. The press on the icon
/// closes the popover before the click itself arrives, and AppKit may drop
/// that click's action or still deliver it. A click whose press is the one
/// that closed the panel leaves it closed; any later press opens it.
enum StatusItemClick: Equatable {
    case open
    case close
    /// The click that already closed the panel: leave it closed.
    case stayClosed

    /// Two press times this close are the same press, read twice; two real
    /// clicks are far further apart.
    static let samePress: TimeInterval = 0.02

    /// How recent a mouse press must be for the panel closing now to be its doing.
    static let pressRecency: TimeInterval = 0.5

    /// Whether the panel closing now was caused by a press on the icon: a
    /// press came just now with the pointer on `itemFrame`. AppKit's y grows
    /// upward, and the top edge counts: a pointer pushed against the top of
    /// the screen sits exactly on it.
    static func pressClosed(pointer: CGPoint, itemFrame: CGRect, secondsSincePress: TimeInterval) -> Bool {
        secondsSincePress >= 0 && secondsSincePress < pressRecency
            && pointer.x >= itemFrame.minX && pointer.x < itemFrame.maxX
            && pointer.y > itemFrame.minY && pointer.y <= itemFrame.maxY
    }

    /// Whether a press came while the panel still fades out (`closeEndsAt`,
    /// system uptime): it is ignored, as Outlook ignores one, rather than
    /// reopening the panel once the close is over.
    static func pressDuringClose(_ press: TimeInterval, _ closeEndsAt: TimeInterval?) -> Bool {
        closeEndsAt.map { press < $0 } ?? false
    }

    /// When the press of the click released at `release` came, from the
    /// system's latest-press reading `latest` (both system uptime). The
    /// reading can miss a trackpad tap; one older than `pressRecency` is an
    /// earlier click's, so the release stands in for the press.
    static func press(latest: TimeInterval, release: TimeInterval) -> TimeInterval {
        release - latest < pressRecency ? latest : release
    }

    /// `closingPress` is when the press on the icon that last closed the
    /// panel came, if one did; `latestPress` is when the latest press came,
    /// on the same clock (system uptime).
    static func action(panelVisible: Bool, closingPress: TimeInterval?, latestPress: TimeInterval) -> StatusItemClick {
        if panelVisible { return .close }
        if let closingPress, abs(latestPress - closingPress) < samePress { return .stayClosed }
        return .open
    }
}

/// What the menu bar panel does when its popover asks to close, as a
/// transient popover does on a click outside or when its window loses key.
/// With the panel's own motion the popover never closes itself: an open
/// panel starts its own close instead, and one that already fades out
/// (until `closeEndsAt`, system uptime) stays until that fade closes it.
enum PopoverCloseRequest: Equatable {
    case allow
    case closeOurWay
    case wait

    static func answer(systemAnimation: Bool, presented: Bool, now: TimeInterval,
                       closeEndsAt: TimeInterval?) -> PopoverCloseRequest {
        if systemAnimation { return .allow }
        if presented { return .closeOurWay }
        return StatusItemClick.pressDuringClose(now, closeEndsAt) ? .wait : .allow
    }
}

/// When the menu bar panel's popover follows its content's size. NSPopover
/// animates a size change on top of its own open or close animation, which
/// stutters, so a change waits until the popover is fully shown and is
/// dropped once it starts to close.
enum PanelSizing: Equatable {
    case closed, opening, shown, closing

    enum Event { case show, didShow, willClose, didClose }

    var followsContent: Bool { self == .shown }

    /// One `show()`; true when the open finishes now. AppKit sends no didShow
    /// to a popover still on screen, as one reopened while its close fade
    /// runs, so the show stands in for it.
    mutating func show(onScreen: Bool) -> Bool {
        self = after(.show)
        return onScreen
    }

    /// Ends the open once; false when it already ended or the panel moved on.
    mutating func finishOpen() -> Bool {
        guard self == .opening else { return false }
        self = after(.didShow)
        return true
    }

    func after(_ event: Event) -> PanelSizing {
        switch (self, event) {
        case (_, .show): return .opening
        case (.opening, .didShow): return .shown
        case (.opening, .willClose), (.shown, .willClose): return .closing
        case (.closing, .didClose): return .closed
        default: return self   // a late notice from an earlier open or close
        }
    }
}

/// The menu bar panel's height outside its speaker list (header, source,
/// volume, footer, margins), plus room for what may show around it.
enum PanelChrome {
    static func height(notices: Int, permissionCard: Bool = false, airPlayNote: Bool = false,
                       presets: Bool = false, liveInputHint: Bool = false,
                       noSpeakerOn: Bool = false, masterSilence: Bool = false, masterLine: Bool = false) -> CGFloat {
        var height: CGFloat = 280   // the hero, with a song and its art, and the 36 pt This Mac row
        // The compact panel shows the newest notice, with a footer line when others wait.
        if notices > 0 { height += 90 }
        if notices > 1 { height += 30 }
        if permissionCard { height += 140 }
        if airPlayNote { height += 70 }
        if presets { height += 38 }
        if liveInputHint { height += 48 }
        if noSpeakerOn { height += 32 }
        if masterSilence { height += 34 }
        if masterLine { height += 18 }
        return height
    }
}

/// The panel's Add by Address row. It is offered once the Cast search found
/// nothing, and its room is kept while the search still runs: the search
/// ends on a timer, often with the panel open, which must not grow then.
enum CastAddRow: Equatable {
    case none, reserved, shown

    /// How long the row takes to fade into the room kept for it.
    static let fadeIn: TimeInterval = 0.15

    static func state(canAdd: Bool, list: CastListState) -> CastAddRow {
        guard canAdd else { return .none }
        switch list {
        case .noneFound, .failed: return .shown
        case .searching: return .reserved
        case .quiet: return .none
        }
    }
}

/// How the menu bar panel opens and closes: it grows out of the menu bar icon
/// on a spring too damped to bounce, and shrinks back quickly as it fades.
/// With Reduce Motion it only fades. Both step the popover window's own frame
/// (`PanelReveal`) around content laid out once at its final size.
struct PanelMotion: Equatable {
    /// Where an open starts, or where a close ends; 1 is a plain fade.
    var scale: Double
    /// The fade, and for a close the shrink too.
    var duration: TimeInterval
    /// A spring for the open's growth; none when 0.
    var stiffness = 0.0
    var damping = 0.0

    static let mass = 1.0

    static func open(reduceMotion: Bool) -> PanelMotion {
        PanelMotion(scale: reduceMotion ? 1 : 0.92, duration: 0.18, stiffness: 441, damping: 38.64)
    }

    /// What is left of the growth when the spring animation ends: the tail
    /// cut there moves the panel's far edge by under half a point.
    static let tail = 0.01

    static func close(reduceMotion: Bool) -> PanelMotion {
        PanelMotion(scale: reduceMotion ? 1 : 0.96, duration: 0.14)
    }

    var grows: Bool { scale != 1 }

    /// 1 is critical damping; just under it the overshoot stays far below a point.
    var dampingRatio: Double { stiffness > 0 ? damping / (2 * (stiffness * Self.mass).squareRoot()) : 1 }

    /// The fraction of the growth the spring overshoots by.
    var overshoot: Double {
        let ratio = dampingRatio
        return ratio < 1 ? exp(-Double.pi * ratio / (1 - ratio * ratio).squareRoot()) : 0
    }

    /// When the growth stays within `tail` of its end; the fade alone without a spring.
    var settles: TimeInterval {
        guard stiffness > 0, grows else { return duration }
        let ratio = min(dampingRatio, 0.999)
        let decay = ratio * (stiffness / Self.mass).squareRoot()
        return max(duration, (-log(Self.tail) - log((1 - ratio * ratio).squareRoot())) / decay)
    }
}

/// How the panel's rows move when one comes, goes or changes height: one
/// ease-out, without a bounce. With Reduce Motion they take their places at once.
enum PanelRowMotion {
    static let duration: TimeInterval = 0.35
    /// The gap between rows that come or go together, and between the
    /// panel's parts as it opens.
    static let stagger: TimeInterval = 0.035
}

/// How the panel's parts fade in and rise as it opens (`PanelIntro`), each a
/// stagger after the one above it.
enum PanelIntroMotion {
    static let duration: TimeInterval = 0.44
    static let lastPart = 6

    static func delay(_ index: Int) -> TimeInterval { 0.09 + Double(index) * PanelRowMotion.stagger }

    static var end: TimeInterval { delay(lastPart) + duration }
}

/// When the open panel takes a new size from its content, on the rows' own
/// curve. A grow starts at once, so the panel opens room as a row comes in; a
/// shrink waits until the rows have settled, gathering the changes that come
/// meanwhile into one step. Both wait for the panel to finish opening. The
/// latest size wins.
struct PanelResize: Equatable {
    static let gather = PanelRowMotion.duration
    static let duration = PanelRowMotion.duration

    private(set) var pending: CGSize?
    private(set) var due: TimeInterval?

    /// When to apply the step this change joins. `settled` is when the
    /// panel's open animation ends; `current` is the content size on screen.
    mutating func changed(to size: CGSize, at now: TimeInterval, settled: TimeInterval,
                          from current: CGSize? = nil) -> TimeInterval {
        pending = size
        // Grown content runs off the bottom edge until its step starts, so a grow never waits out the gather.
        let grows = current.map { size.height > $0.height } ?? false
        let when = min(due ?? .infinity, max(now + (grows ? 0 : Self.gather), settled))
        due = when
        return when
    }

    /// The size to animate to, once its step is due.
    mutating func take(at now: TimeInterval) -> CGSize? {
        guard let due, now >= due - 0.001, let size = pending else { return nil }
        pending = nil
        self.due = nil
        return size
    }

    /// The popover's window frame for content of `size`, its top edge (under
    /// the icon) and its middle where they are. The popover itself would set
    /// it in one frame. Its height is in whole points: AppKit rounds a
    /// window's origin, which moved the top edge 1 pt on a fold's odd frames.
    static func windowFrame(_ frame: CGRect, content: CGSize, to size: CGSize) -> CGRect {
        let dw = size.width - content.width
        let height = (frame.height + size.height - content.height).rounded(.up)
        return CGRect(x: frame.minX - dw / 2, y: frame.maxY - height, width: frame.width + dw, height: height)
    }
}

/// The open panel's window frame for each content size, worked out from the
/// frame the popover itself gave it once the open was over. A resize that
/// starts while another runs aims from there too, never from the half-grown
/// window, so the top edge under the icon never drifts.
struct PanelRest: Equatable {
    private(set) var frame: CGRect
    private(set) var content: CGSize
    /// The menu bar icon's middle (screen x) when `frame` was set; nil if unknown.
    private(set) var icon: CGFloat?

    init(frame: CGRect, content: CGSize, icon: CGFloat? = nil) {
        self.frame = frame
        self.content = content
        self.icon = icon
    }

    /// Where the next resize aims from: the window as it is when no step
    /// runs, as AppKit may have moved the open panel since; else the rest.
    static func next(_ rest: PanelRest?, stepRunning: Bool, window: CGRect, content: CGSize,
                     icon: CGFloat? = nil) -> PanelRest {
        guard stepRunning, let rest else { return PanelRest(frame: window, content: content, icon: icon) }
        return rest
    }

    /// The frame for content of `size`, with the icon's middle now at `now`,
    /// which becomes the new rest.
    mutating func move(to size: CGSize, icon now: CGFloat? = nil) -> CGRect {
        var aim = PanelResize.windowFrame(frame, content: content, to: size)
        // Once it learns the size the popover re-centers the window on the icon, as far as a screen edge lets it.
        if let then = icon, let now {
            let off = frame.midX - then
            let mid = abs(off) <= 1 ? aim.midX + now - then : off < 0 ? min(now, aim.midX) : max(now, aim.midX)
            aim.origin.x += mid - aim.midX
        }
        frame = aim
        content = size
        icon = now ?? icon
        return frame
    }
}

/// The steps of the popover window's frame as the panel opens or closes,
/// each with its edges on the pixel grid.
enum PanelReveal {
    /// The time per step: a frame at 120 Hz, which a 60 Hz display shows every other one of.
    static let step: TimeInterval = 1.0 / 120

    /// When the open's last step has had its frame.
    static func duration(_ motion: PanelMotion) -> TimeInterval { Double(scales(motion, step: step).count) * step }

    /// `body`, the panel's window frame, scaled by `scale` about the arrow's
    /// tip, its top and bottom rounded to the nearest `pixel`, its middle and
    /// each half of its width moved by whole points; with no `pixel`, unrounded.
    static func body(_ body: CGRect, scale: Double, about tip: CGPoint, pixel: CGFloat) -> CGRect {
        let s = CGFloat(scale)
        func snap(_ value: CGFloat) -> CGFloat { pixel > 0 ? (value / pixel).rounded() * pixel : value }
        func scaled(_ value: CGFloat, _ origin: CGFloat) -> CGFloat { snap(origin + (value - origin) * s) }
        // The system draws its arrow at the window's middle and keeps the window on whole points, so a
        // half-point side edge put the arrow half a point off the tip on every odd width.
        let middle = body.midX - ((body.midX - tip.x) * (1 - s)).rounded()
        let half = body.width / 2 - (body.width / 2 * (1 - s)).rounded()
        let minX = pixel > 0 ? middle - half : scaled(body.minX, tip.x)
        let width = pixel > 0 ? 2 * half : scaled(body.maxX, tip.x) - minX
        let minY = scaled(body.minY, tip.y), maxY = scaled(body.maxY, tip.y)
        return CGRect(x: minX, y: minY, width: width, height: maxY - minY)
    }

    /// Where `content`, laid out in the window at its `rest` frame, goes in the
    /// window at `step`, so it stays put on screen and the window clips it.
    static func content(_ content: CGRect, rest: CGRect, step: CGRect) -> CGRect {
        content.offsetBy(dx: rest.minX - step.minX, dy: rest.minY - step.minY)
    }

    /// The arrow's tip on screen, which the window and its content scale
    /// about: under the icon's middle `icon`, on the top edge of the window at
    /// `rest`, and inside it, so it stays on the panel's own screen.
    static func tip(icon: CGFloat, rest: CGRect) -> CGPoint {
        // Whole points, so the window's pixel-snapped steps never move the content's anchor.
        CGPoint(x: min(max(icon, rest.minX), rest.maxX).rounded(), y: rest.maxY.rounded())
    }

    /// The transform for a layer that draws the content `scale` times its size
    /// with the point laid at `anchor` drawn at `tip`; Core Animation applies
    /// it about the layer's position, `offset` from `anchor`. All in the
    /// layer's superlayer's coordinates, where the transform acts.
    static func contentScale(_ scale: Double, tip: CGPoint, anchor: CGPoint, offset: CGVector) -> CGAffineTransform {
        let s = CGFloat(scale)
        return CGAffineTransform(a: s, b: 0, c: 0, d: s, tx: tip.x - anchor.x - (1 - s) * offset.dx,
                                 ty: tip.y - anchor.y - (1 - s) * offset.dy)
    }

    /// The open's spring, one scale per `step` from `motion.scale` to exactly 1
    /// at `motion.settles`, matching a `CASpringAnimation` with no initial velocity.
    static func scales(_ motion: PanelMotion, step: TimeInterval) -> [Double] {
        guard motion.grows, motion.stiffness > 0, step > 0 else { return [motion.scale, 1] }
        let natural = (motion.stiffness / PanelMotion.mass).squareRoot()
        let ratio = min(motion.dampingRatio, 0.999)
        let damped = natural * (1 - ratio * ratio).squareRoot()
        let count = Int((motion.settles / step).rounded(.up))
        return (0...count).map { index in
            guard index > 0 else { return motion.scale }
            guard index < count else { return 1 }
            let t = Double(index) * step
            let left = exp(-ratio * natural * t) * (cos(damped * t) + ratio * natural / damped * sin(damped * t))
            return 1 - (1 - motion.scale) * left
        }
    }

    /// The close's shrink from `start` to `motion.scale`, one scale per `step`
    /// over `motion.duration`, on Core Animation's ease-in curve (0.42, 0, 1, 1).
    static func shrinks(from start: Double, _ motion: PanelMotion, step: TimeInterval) -> [Double] {
        guard motion.grows, motion.duration > 0, step > 0 else { return [start, motion.scale] }
        let count = Int((motion.duration / step).rounded(.up))
        return (0...count).map { index in
            guard index > 0 else { return start }
            guard index < count else { return motion.scale }
            let time = Double(index) * step / motion.duration
            // The curve gives time and progress as functions of one parameter; find it for this time.
            var low = 0.0, high = 1.0
            for _ in 0..<40 {
                let u = (low + high) / 2
                let v = 1 - u
                if (1.26 * v * v + (3 * v + u) * u) * u < time { low = u } else { high = u }
            }
            let u = (low + high) / 2
            return start + (motion.scale - start) * (3 * (1 - u) + u) * u * u
        }
    }
}

/// The arrow the panel draws over the popover's own, which the system edges
/// in its bare material, so the arrow reads in the panel's backing like the box.
enum PanelArrow {
    /// 13 pt high, the popover's top safe area inset; 2 pt wider than a 28 pt base, to cover its soft edge.
    static let size = CGSize(width: 30, height: 13)
    /// What the arrow's base keeps clear of the window's side edges for its rounded corners;
    /// an estimate, since AppKit does not publish the popover's corner radius.
    static let cornerRoom: CGFloat = 10

    /// Where the arrow goes on screen for the popover window at `window`:
    /// apex on the window's top edge at the arrow's `tip`, where the system
    /// draws its own, kept clear of the window's corners.
    static func frame(in window: CGRect, tip: CGPoint) -> CGRect {
        let inset = size.width / 2 + cornerRoom
        let apex = min(max(tip.x, window.minX + inset), window.maxX - inset)
        return CGRect(x: apex - size.width / 2, y: window.maxY - size.height, width: size.width, height: size.height)
    }
}

/// How a zone folds or unfolds in the menu bar panel: the rows fade, the
/// arrow turns and the panel resizes as one motion that starts with the
/// click, on the main window's fold progress. With Reduce Motion it all changes at once.
struct PanelFold: Equatable {
    /// The main window's fold time (`PowerMotion.duration`).
    static let duration: TimeInterval = 0.25

    /// How long the panel's resize and the rows' movement take; 0 is at once.
    var duration: TimeInterval

    init(reduceMotion: Bool) { duration = reduceMotion ? 0 : Self.duration }

    var moves: Bool { duration > 0 }

    /// Whether the panel's window takes its content's height on each frame,
    /// at `now`, for the latest fold that started at `start`.
    /// A little past the motion, so its last frame's height still arrives.
    func follows(since start: TimeInterval, at now: TimeInterval) -> Bool {
        moves && now >= start && now - start <= duration + 0.05
    }

    /// What a zone shows of itself: while a fold moves, only its own moving
    /// area, so the rows below never slide over its fading rows; at rest
    /// room to spare, so focus rings aren't cut.
    static func clip(_ rect: CGRect, moving: Bool) -> CGRect {
        moving ? rect : rect.insetBy(dx: -40, dy: -40)
    }
}

/// The menu bar panel's spacing and columns, from 2x captures on the Mac.
/// One gap separates what shows of the now playing card, the preset row, the
/// volume knob, This Mac's circles, the divider and the list's first circle.
enum PanelLayout {
    static let gap: CGFloat = 12
    /// The panel stack's spacing.
    static let spacing: CGFloat = 10
    /// The preset icon sits this far under its 34 pt row's top (14 Nov
    /// capture) and above its bottom, a speaker's circle inside its 36 pt
    /// row; the slider's knob fills its row.
    static let presetTopInset: CGFloat = 11.5, presetInset: CGFloat = 9.5, rowInset: CGFloat = 5
    /// What a borderless menu kept right of its chevron (14 Nov capture), kept by the card's and the preset row's own.
    static let menuChevronInset: CGFloat = 6.5
    /// What the volume number's frame keeps right of its last digit.
    static let digitBearing: CGFloat = 1.5
    /// The now playing card's padding.
    static let cardPadding: CGFloat = 10
    /// The icon column's box, This Mac's circle's, and the gap before the text column.
    static let iconBox: CGFloat = 26, iconGap: CGFloat = 9
    /// Where the preset label and name, the slider and This Mac's names start.
    static let textColumn = iconBox + iconGap
    /// The preset row's own chevron, drawn at the card's chevron's size.
    static let chevronPoint: CGFloat = 9
    /// From the content's trailing edge: the card's chevron, the preset chevron and the volume number.
    static var trailingInk: [CGFloat] {
        [cardPadding + menuChevronInset, presetTrailing, volumeTrailing + digitBearing]
    }
    /// Above the preset row, under the card (on top of the stack's spacing).
    static let cardToPreset: CGFloat = gap - spacing - presetTopInset
    /// The card's bottom to the preset icon.
    static let cardToPresetInk: CGFloat = spacing + presetTopInset + cardToPreset
    /// Above the volume when no preset row shows (on top of the stack's spacing); the knob fills its row.
    static let cardToVolume: CGFloat = gap - spacing

    /// Above the volume, under the preset row (on top of the stack's spacing).
    static let presetToVolume: CGFloat = gap - presetInset - spacing
    /// Between the volume and This Mac's rows.
    static let volumeToRows: CGFloat = gap - rowInset
    /// Above the divider, under This Mac's rows.
    static let rowsToDivider: CGFloat = gap - rowInset
    /// Under the divider (on top of the stack's spacing).
    static let dividerToList: CGFloat = gap - spacing - rowInset
    /// The preset menu's and the volume row's trailing padding.
    static let presetTrailing: CGFloat = cardPadding + menuChevronInset, volumeTrailing: CGFloat = cardPadding + menuChevronInset - digitBearing

    static let presetRowHeight: CGFloat = 34
    /// The preset row's label stays where a plain row centres it, so the card's gap above
    /// holds when the picked preset's name shows under it; the row grows down by that much.
    static func presetRow(label: CGFloat, line: CGFloat) -> (labelTop: CGFloat, height: CGFloat) {
        let top = max(0, (presetRowHeight - label) / 2)
        return (top, max(presetRowHeight, top + label + line + max(0, top - line / 2)))
    }

    /// The gaps that show, top to bottom.
    static var gaps: [CGFloat] {
        [cardToPresetInk, spacing + cardToVolume, presetInset + spacing + presetToVolume, volumeToRows + rowInset,
         rowInset + rowsToDivider, spacing + dividerToList + rowInset]
    }
}

/// Which answers of a background read of macOS's state still hold when they
/// reach the main thread: only the newest read's, and its login item status
/// only if Launch at Login wasn't switched while it ran, and its apps and
/// inputs only if the source picker wasn't refreshed meanwhile.
struct ExternalReads: Equatable {
    struct Ticket: Equatable {
        let read: Int, loginChanges: Int, sourcePushes: Int
    }

    private(set) var reads = 0
    private(set) var loginChanges = 0
    private(set) var sourcePushes = 0

    mutating func begin() -> Ticket {
        reads += 1
        return Ticket(read: reads, loginChanges: loginChanges, sourcePushes: sourcePushes)
    }

    mutating func loginChanged() { loginChanges += 1 }

    mutating func sourcesPushed() { sourcePushes += 1 }

    func applies(_ ticket: Ticket) -> Bool { ticket.read == reads }

    func loginApplies(_ ticket: Ticket) -> Bool { applies(ticket) && ticket.loginChanges == loginChanges }

    func sourcesApply(_ ticket: Ticket) -> Bool { applies(ticket) && ticket.sourcePushes == sourcePushes }
}

/// When work that follows a menu bar panel open or close may run: once its
/// animation is over. Main-thread work that lands inside it drops frames.
struct PanelQuiet: Equatable {
    enum Animation { case open, close }

    /// The popover's own grow and fade (`system`), from the click to the end
    /// of its bounce and of its fade as measured on the Mac; else the
    /// panel's own motion (`PanelMotion`), an open's until its last step has shown (`PanelReveal`)
    /// and, unless Reduce Motion skips them (`intro`), its parts have faded in (`PanelIntroMotion`).
    static func duration(_ animation: Animation, system: Bool, intro: Bool = true) -> TimeInterval {
        switch (animation, system) {
        case (.open, true): return 0.6
        case (.close, true): return 0.25
        case (.open, false): return max(PanelReveal.duration(.open(reduceMotion: false)), intro ? PanelIntroMotion.end : 0)
        case (.close, false): return PanelMotion.close(reduceMotion: false).duration
        }
    }

    var system = false

    /// System uptime when the last animation ends.
    private(set) var busyUntil: TimeInterval = 0

    init(system: Bool = false) { self.system = system }

    mutating func began(_ animation: Animation, at now: TimeInterval, intro: Bool = true) {
        busyUntil = max(busyUntil, now + Self.duration(animation, system: system, intro: intro))
    }

    func wait(at now: TimeInterval) -> TimeInterval { max(0, busyUntil - now) }
}

/// Work waiting for `PanelQuiet`, at most one per label.
struct QuietQueue: Equatable {
    var quiet = PanelQuiet()
    private(set) var waiting = Set<String>()

    enum Step: Equatable {
        case wait(TimeInterval)
        case run
    }

    /// False when work under `label` already waits: the new request is dropped.
    mutating func enqueue(_ label: String) -> Bool { waiting.insert(label).inserted }

    /// Waiting work under `label`, checked at `now`: it waits on while an
    /// open or close animates (one may have begun since it last checked),
    /// else it runs and leaves the queue.
    mutating func step(_ label: String, at now: TimeInterval) -> Step {
        let wait = quiet.wait(at: now)
        if wait > 0 { return .wait(wait) }
        waiting.remove(label)
        return .run
    }
}

/// How strongly a scrolling column fades at its top and bottom edges, from 0
/// (nothing hidden past that edge) to 1 (at least the fade's height hidden).
struct ScrollEdgeFades: Equatable {
    var top: CGFloat
    var bottom: CGFloat

    static let none = ScrollEdgeFades(top: 0, bottom: 0)

    /// `visibleTop` and `visibleHeight` give the visible part in content
    /// coordinates; `fade` is the height over which an edge reaches full strength.
    static func of(contentHeight: CGFloat, visibleTop: CGFloat, visibleHeight: CGFloat,
                   fade: CGFloat) -> ScrollEdgeFades {
        guard fade > 0 else { return .none }
        func strength(_ hidden: CGFloat) -> CGFloat { min(max(hidden / fade, 0), 1) }
        return ScrollEdgeFades(top: strength(visibleTop),
                               bottom: strength(contentHeight - visibleTop - visibleHeight))
    }
}

/// The entries of the source picker, in the order it lists them.
enum SourceList {
    struct Entry: Equatable {
        /// `id` is `AudioSource.defaultsValue`: "" for the whole system, the
        /// bundle ID for an app, "input:<uid>" for an input device.
        let id, name: String
        let isInput: Bool
        /// False only for the chosen input device while it is unplugged.
        var connected = true
        /// False for the chosen input device while it is unplugged or a hands-free input,
        /// and in the several-apps menu for a checked app that isn't running.
        var available = true
    }

    /// The whole system first, then the apps by name, then the input devices
    /// by name, the UID breaking ties. The chosen app stays listed while it isn't
    /// running (its name comes from `chosenAppName`), so the picker still
    /// says what will be captured; so does a chosen input device that is
    /// unplugged, listed last as `unpluggedInputName`, not connected.
    /// Devices without a UID can't be chosen and are skipped, and a Bluetooth
    /// headset's hands-free input (`AudioDevices.isHandsFreeInput`) is left
    /// out; a chosen one is listed last under its name, not available. While
    /// no mix is chosen, `lastMix` (S354) is listed where a chosen mix would be.
    static func entries(systemName: String,
                        apps: [(bundleID: String, name: String)],
                        inputs: [Input],
                        chosen: AudioSource,
                        chosenAppName: (String) -> String,
                        mixName: (AppMixMode, [String]) -> String = { $1.joined(separator: ", ") },
                        unpluggedInputName: String = "",
                        lastMix: AudioSource? = nil) -> [Entry] {
        var mixEntry: [Entry] = []
        var listedMix = lastMix
        if case .mix = chosen { listedMix = chosen }
        if let listedMix, case .mix(let mode, let ids) = listedMix {
            let names = ids.map { id in apps.first { $0.bundleID == id }?.name ?? chosenAppName(id) }
            mixEntry = [Entry(id: listedMix.defaultsValue, name: mixName(mode, names), isInput: false)]
        }
        var appEntries = apps.map { Entry(id: $0.bundleID, name: $0.name, isInput: false) }
        if case .app(let bundleID) = chosen, !appEntries.contains(where: { $0.id == bundleID }) {
            appEntries.append(Entry(id: bundleID, name: chosenAppName(bundleID), isInput: false))
            appEntries.sort { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
        }
        var inputEntries = inputs.filter { leftOut($0) == nil }.map {
            Entry(id: AudioSource.input(uid: $0.uid).defaultsValue, name: $0.name, isInput: true)
        }.sorted {
            let order = $0.name.localizedCaseInsensitiveCompare($1.name)
            return order == .orderedSame ? $0.id < $1.id : order == .orderedAscending
        }
        if case .input(let uid) = chosen {
            let plugged = inputs.first { $0.uid == uid }
            if plugged.map({ leftOut($0) != nil }) ?? true {
                inputEntries.append(Entry(id: chosen.defaultsValue, name: plugged?.name ?? unpluggedInputName,
                                          isInput: true, connected: plugged != nil, available: false))
            }
        }
        return [Entry(id: AudioSource.system.defaultsValue, name: systemName, isInput: false)]
            + mixEntry + appEntries + inputEntries
    }

    /// The apps the several-apps menu offers: the running apps, plus the
    /// checked ones and, while no mix is chosen, `lastMix`'s (S354) that
    /// aren't running, so each can still be unchecked or picked again. By
    /// name, as the picker sorts.
    static func mixApps(_ apps: [(bundleID: String, name: String)], checked: [String],
                        chosenAppName: (String) -> String, chosen: AudioSource = .system,
                        lastMix: AudioSource? = nil) -> [Entry] {
        var entries = apps.map { Entry(id: $0.bundleID, name: $0.name, isInput: false) }
        var listedMix = lastMix
        if case .mix = chosen { listedMix = chosen }
        var kept: [String] = []
        if let listedMix, case .mix(_, let ids) = listedMix { kept = ids }
        for id in checked + kept where !entries.contains(where: { $0.id == id }) {
            entries.append(Entry(id: id, name: chosenAppName(id), isInput: false, available: false))
        }
        return entries.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    /// An input device as Core Audio lists it; `transport` is
    /// `kAudioDeviceTransportType…`, 0 when the device doesn't say, and
    /// `inputSubTransports` an aggregate's (`AudioDevices.Device`).
    struct Input {
        let uid, name: String
        let transport: UInt32
        var inputSubTransports: [UInt32] = []
    }

    /// Why the picker leaves an input out, for the debug log; nil when it lists it.
    static func leftOut(_ input: Input) -> String? {
        if input.uid.isEmpty { return "no UID" }
        if AudioDevices.isHandsFreeInput(transport: input.transport, inputSubTransports: input.inputSubTransports) {
            return "a Bluetooth hands-free input, which would switch the headset to call mode"
        }
        return nil
    }

    /// One debug-log line per input device: its transport and whether the
    /// picker lists it.
    static func logLines(_ inputs: [Input]) -> [String] {
        inputs.map { input in
            let verdict = leftOut(input).map { "left out: \($0)" } ?? "listed"
            let subs = input.inputSubTransports.isEmpty ? ""
                : " (sub-device inputs \(input.inputSubTransports.map(AudioDevices.transportCode).joined(separator: ", ")))"
            return "[AudioSync] source picker: input \"\(input.name)\" (\(input.uid)), "
                + "transport \(AudioDevices.transportCode(input.transport))\(subs): \(verdict)"
        }
    }
}

/// Closing a PIN or password prompt that nothing waits for any more
/// (`NativeAirPlayModel.withdrawPrompt`). The app can close it only while
/// it is the frontmost modal window, or it would close another alert in its
/// place. With another modal over it (an alert opened from its run loop),
/// the close stays pending and is tried again until the prompt is frontmost
/// or gone, so it never stays open for a PIN that goes nowhere. The model
/// has already let go of the prompt, so whatever it returns is no answer.
struct PromptWithdrawal {
    enum Step: Equatable {
        /// Close the prompt now.
        case close
        /// Another modal is on top: try again shortly.
        case wait
        /// Nothing to do.
        case none
    }

    /// A withdrawn prompt is still open under another modal window.
    private(set) var pending = false

    /// The open prompt was taken back. `open`: the prompt still runs;
    /// `frontmost`: it is the frontmost modal window. `.wait` starts the
    /// retries; while they run, a second withdrawal starts none.
    mutating func withdraw(open: Bool, frontmost: Bool) -> Step {
        guard open, !pending else { return .none }
        return step(frontmost: frontmost)
    }

    /// A retry while the close is pending.
    mutating func retry(open: Bool, frontmost: Bool) -> Step {
        guard pending else { return .none }
        guard open else { pending = false; return .none }
        return step(frontmost: frontmost)
    }

    /// The prompt returned (closed or answered): a close still pending
    /// would otherwise hit the next prompt.
    mutating func ended() { pending = false }

    private mutating func step(frontmost: Bool) -> Step {
        pending = !frontmost
        return frontmost ? .close : .wait
    }
}

/// Where a modal prompt or alert starts its modal loop from. A loop
/// started inside a main-queue block holds back every later main-queue
/// block (the sender's events among them) until it ends.
enum PromptStart {
    static func later(_ body: @escaping () -> Void) {
        RunLoop.main.perform(inModes: [.common], block: body)
        CFRunLoopWakeUp(CFRunLoopGetMain())   // perform alone waits for the loop's next wake
    }
}

/// Equalizer settings as the app stores them (JSON in UserDefaults).
enum StoredEqualizer {
    /// The saved settings, or the defaults when no data or no JSON object is
    /// saved. A value that doesn't read costs only itself, as on Windows: the
    /// switch is off, the preamp or a band 0 dB. A band count other than the
    /// equalizer's (from a build with different bands) keeps the saved bands,
    /// flat for missing ones, extras dropped.
    static func decode(_ data: Data?) -> Equalizer.Settings {
        guard let data, let saved = try? JSONDecoder().decode(Lenient.self, from: data)
        else { return Equalizer.Settings() }
        let count = Equalizer.frequencies.count
        let gains = (saved.gains ?? []).map { $0.db ?? .nan }
        var stepped = Equalizer.Settings()
        stepped.enabled = saved.enabled ?? false
        stepped.preamp = Equalizer.quantized(saved.preamp ?? 0)
        stepped.gains = (Array(gains.prefix(count)) + [Double](repeating: 0, count: max(0, count - gains.count)))
            .map(Equalizer.quantized)
        return stepped
    }

    private struct Lenient: Decodable {
        enum Key: String, CodingKey { case enabled, preamp, gains }
        struct Gain: Decodable {
            let db: Double?
            init(from decoder: Decoder) throws { db = try? decoder.singleValueContainer().decode(Double.self) }
        }
        let enabled: Bool?, preamp: Double?, gains: [Gain]?
        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: Key.self)
            enabled = try? values.decode(Bool.self, forKey: .enabled)
            preamp = try? values.decode(Double.self, forKey: .preamp)
            gains = try? values.decode([Gain].self, forKey: .gains)
        }
    }

    static func encode(_ settings: Equalizer.Settings) -> Data? {
        try? JSONEncoder().encode(settings)
    }
}

/// Whether AudioSync shows its Dock icon. `windows` counts the regular windows
/// on screen or minimized: main, Settings, Equalizer, Guide, Web Remote, Setup.
enum DockIcon {
    static func shows(windows: Int, hidesWhenClosed: Bool) -> Bool { !hidesWhenClosed || windows > 0 }
}

/// The built-in speakers' macOS volume on their row: a value button, where
/// other local rows show their delay, opens a panel holding its slider.
enum SystemVolumeCue {
    /// The level as the button and the slider show it: a whole percent, 0 to 100.
    static func percent(_ level: Double) -> Int { Int((min(1, max(0, level)) * 100).rounded()) }

    /// Only the reference output, the built-in speakers, has the button and
    /// the panel, and only while its device has a settable volume.
    static func shown(isReference: Bool, level: Double?) -> Bool { isReference && level != nil }

    /// The panel shows while its row toggled it open and the button shows.
    static func panelOpen(toggled: Bool, isReference: Bool, level: Double?) -> Bool {
        toggled && shown(isReference: isReference, level: level)
    }

    /// The level the slider and button show: while the user holds the slider
    /// the device's reports wait, so a report of an earlier step can't pull it back.
    static func shownLevel(read: Double?, held: Bool, shown: Double?) -> Double? {
        held && read != nil ? shown ?? read : read
    }
}

/// The preset in use (S264): the one last chosen keeps its name, edited
/// once the room no longer plays it, until another is chosen, it is deleted or
/// none of its speakers is on; with none chosen, the first exact match.
enum PresetInUse: Equatable {
    case notInUse
    case exact(String)
    case edited(String)

    var id: String? {
        switch self {
        case .notInUse: return nil
        case .exact(let id), .edited(let id): return id
        }
    }

    static func resolve(chosen: String?, presets: [SpeakerPreset], scene: PresetScene) -> PresetInUse {
        if let chosen, let preset = presets.first(where: { $0.id == chosen }),
           preset.members.contains(where: { member in scene.on.contains { $0.key == member.key } }) {
            return PresetCore.matches(preset, scene) ? .exact(chosen) : .edited(chosen)
        }
        return PresetCore.current(presets, scene).map(PresetInUse.exact) ?? .notInUse
    }
}

/// A row that opens a choice: its name, then the choice in use
/// as a grey second line, or a plain row while none is.
enum ChoiceLine {
    /// The Presets row's: the preset recalled, saved or updated last, until it is deleted.
    static func preset(_ rows: [PresetRow]) -> String? { rows.first(where: \.picked)?.name }

    /// The Equalizer row's: the curve while it is on, Custom once shaped by hand.
    static func equalizer(on: Bool, curve: String) -> String? { on ? curve : nil }

    /// Whether the row takes the new line's height. A band moved by hand turns the
    /// curve to `adjusted`, which keeps the height until a choice is picked or cleared.
    static func resizes(from old: String?, to new: String?, adjusted: String?) -> Bool {
        old != new && (old == nil || new == nil || new != adjusted)
    }
}

/// What a choice's second line shows (`ChoiceLineView`).
struct ChoiceLineHold: Equatable {
    /// The line whose height the row keeps.
    var held: String?
    var shown: String?
    /// Kept while the line folds away, so it doesn't empty first.
    var last: String

    init(_ line: String?) {
        held = line
        shown = line
        last = line ?? ""
    }

    /// A choice picked or cleared: the row takes the line's height.
    mutating func set(_ line: String?) {
        if let line { last = line }
        held = line
        shown = line
    }

    /// The text changed at the same height, as a curve shaped by hand does.
    mutating func adjust(_ line: String?) {
        if let line { last = line }
        shown = line
    }
}

/// The house push button that replaces the system bezel on the plain
/// buttons: the brand teal at `fill` opacity behind `text`. The text is a step
/// past the small-text teal, which falls to 3.8:1 pressed on the windows' grey.
enum HouseButton {
    static func fill(hovered: Bool, pressed: Bool, dark: Bool) -> Double {
        if pressed { return dark ? 0.30 : 0.28 }
        if hovered { return dark ? 0.20 : 0.18 }
        return dark ? 0.14 : 0.12
    }

    static func text(dark: Bool) -> BrandRGB {
        dark ? BrandTokens.Dark.logo : BrandTokens.Light.tealDeep
    }

    /// A destructive button's text, also its tint at half `fill`. The light red is
    /// deeper than the error text, which falls under 4.5:1 on the windows' grey.
    static func destructiveText(dark: Bool) -> BrandRGB {
        dark ? BrandTokens.Dark.errorText : BrandRGB(red: 160 / 255, green: 24 / 255, blue: 16 / 255)
    }
}

/// A name typed in place where one is suggested, as the placeholder (a saved
/// curve's): what to apply, nil for nothing. As a new preset's name, clicking
/// away from an empty field saves nothing.
enum InPlaceName {
    static func applied(typed: String, suggested: String, returned: Bool) -> String? {
        if !typed.trimmingCharacters(in: .whitespaces).isEmpty { return typed }
        return returned ? suggested : nil
    }
}

/// A drag of the master slider sends positions, each a move only from the number it was taken at (S502).
struct MasterDrag {
    private var start: CGPoint?
    private var epoch = 0

    /// `SystemMaster.epoch` as the drag from `start` was taken; it is `now` as one begins.
    mutating func taken(from start: CGPoint, at now: Int) -> Int {
        if self.start != start { (self.start, epoch) = (start, now) }
        return epoch
    }

    mutating func letGo() { start = nil }
}

/// The master volume slider's track, shared by the main window and the menu bar panel.
enum MasterTrack {
    static let knob: CGFloat = 16
    /// Fits "100" in the body font's monospaced digits.
    static let numberWidth: CGFloat = 25

    enum Key { case up, down, pageUp, pageDown, home, end }

    /// The knob's leading edge for a 0...100 `level`: the knob stays inside the track at both ends.
    static func knobX(width: CGFloat, level: Double) -> CGFloat {
        (width - knob) * CGFloat(max(0, min(100, level)) / 100)
    }

    /// The level under the pointer at `x`, the knob's centre following it.
    static func level(at x: CGFloat, width: CGFloat) -> Double {
        guard width > knob else { return 0 }
        return max(0, min(100, Double((x - knob / 2) / (width - knob)) * 100))
    }

    /// Arrows step 1, Page Up and Down 10, Home and End go to either end.
    static func level(after key: Key, from level: Double) -> Double {
        let now = level.rounded()
        switch key {
        case .up: return min(100, now + 1)
        case .down: return max(0, now - 1)
        case .pageUp: return min(100, now + 10)
        case .pageDown: return max(0, now - 10)
        case .home: return 0
        case .end: return 100
        }
    }

    /// A scroll over the slider, positive upwards, moves it by the volume
    /// keys' step: one per wheel notch, or per 10 points of a trackpad swipe.
    static func level(afterScroll delta: Double, precise: Bool, from level: Double) -> Double {
        let notches = precise ? delta / 10 : delta > 0 ? 1 : delta < 0 ? -1 : 0
        return max(0, min(100, level + notches * VolumeKeys.step))
    }
}
