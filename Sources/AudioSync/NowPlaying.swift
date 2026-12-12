import AppKit
import CoreImage
import ImageIO

/// Track info and transport control for scriptable players (Spotify, Music).
///
/// macOS no longer lets third-party apps read the system-wide Now Playing
/// center, so this talks to the players directly over Apple Events. A player
/// not yet known to be allowed gets one waiting Apple event (`AutomationConsent`),
/// plus quiet ones that can't prompt while it is out; the waiting one raises
/// the "AudioSync wants to control …" prompt (NSAppleEventsUsageDescription).
/// Scripts run on a background queue, never on the main thread, so a hung
/// player or a pending consent prompt can't freeze the menu bar. A player is only ever scripted while it is running: every
/// script checks `is running` itself, so a player that is quitting is not
/// relaunched.
final class NowPlayingMonitor {

    struct Track: Equatable {
        let bundleID: String
        let appName: String
        let title: String
        let artist: String
        let album: String
        let isPlaying: Bool
        var artwork: NSImage?
        /// The cover is on its way (`ArtHold`).
        var artPending = false
        /// Nil when the player gives no length, as for a radio stream.
        var position: Position? = nil
        /// As the explicit pause reads it (`ExplicitPause.playerState`).
        var playerState: Bool? = nil
        /// Nil where the player doesn't take the command, which hides its button.
        var shuffle: Bool? = nil
        var repeatMode: RepeatMode? = nil
        /// The player's own id of the song, for the debug log and `TrackSlide.change`.
        var songID = ""
        /// The command numbers a player read through `NowPlayingAdapter` reports; nil for Spotify
        /// and Music, which take every transport command.
        var commands: Set<Int>? = nil

        /// Whether the card shows `command`'s button.
        func takes(_ command: Command) -> Bool {
            guard commands != nil else { return true }
            return NowPlayingAdapter.commandID(command, of: self) != nil
        }

        /// Leaves `position` out: it moves on all the time, and only a jump
        /// is news (`Position.jumped`).
        static func == (a: Track, b: Track) -> Bool {
            a.bundleID == b.bundleID && a.title == b.title && a.artist == b.artist
                && a.album == b.album && a.isPlaying == b.isPlaying && a.playerState == b.playerState
                && a.shuffle == b.shuffle && a.repeatMode == b.repeatMode && a.commands == b.commands
                && (a.artwork == nil) == (b.artwork == nil)
        }
    }

    /// `reading` when it reports `source` as playing (S19); only a `running`
    /// monitor's reading is live.
    static func sourcePlaying(_ reading: Track?, running: Bool, source: AudioSource) -> Track? {
        guard running, let track = reading, track.isPlaying else { return nil }
        switch source {
        case .system: return track
        case .app(let bundleID): return track.bundleID == bundleID ? track : nil
        case .mix(.only, let ids): return ids.contains(track.bundleID) ? track : nil
        case .mix(.allExcept, let ids): return ids.contains(track.bundleID) ? nil : track
        case .input: return nil
        }
    }

    /// How far into its track a player was when read, and the track's
    /// length, in seconds, for receivers that show progress (P126).
    struct Position: Equatable {
        let elapsed: TimeInterval
        let length: TimeInterval
        /// `ProcessInfo.systemUptime`, so a clock step can't move the track.
        let readAt: TimeInterval
        let playing: Bool

        /// A seek, or a player clock this far off the Mac's, counts as a jump;
        /// less is the scripts' own timing.
        static let jumpTolerance: TimeInterval = 2

        /// Where the track is at `uptime` (`ProcessInfo.systemUptime`).
        func elapsed(at uptime: TimeInterval) -> TimeInterval {
            guard playing else { return elapsed }
            return min(length, elapsed + max(0, uptime - readAt))
        }

        /// Whether `new` is somewhere `old` doesn't run on to: a seek, another
        /// length, or a position coming or going.
        static func jumped(from old: Position?, to new: Position?) -> Bool {
            guard let old, let new else { return (old == nil) != (new == nil) }
            return abs(new.length - old.length) > jumpTolerance
                || abs(new.elapsed - old.elapsed(at: new.readAt)) > jumpTolerance
        }

        /// Whether the track moved on between two readings, by at least half
        /// the time between them: a paused or stalled player can still report
        /// itself as playing.
        static func advances(from old: Position, to new: Position) -> Bool {
            let span = new.readAt - old.readAt
            guard span > 0, new.playing, abs(new.length - old.length) <= jumpTolerance else { return false }
            let moved = new.elapsed - old.elapsed
            return moved > 0 && moved >= span / 2
        }
    }

    /// Whether a reading that finds no track replaces the track shown, kept
    /// apart from AppKit so the logic suite can drive it.
    struct EmptyReadings {
        static let dropSpan: TimeInterval = 4
        private(set) var inARow = 0
        /// When the first empty reading of `inARow` started.
        private var firstEmptyAt: TimeInterval = 0

        /// What the last track's player answered when no track was read.
        enum Empty {
            /// An error, no answer within 2 s, or a paused player with no track name.
            case unreadable
            case stopped
            /// Playing something without a name (a Spotify ad, an untitled file).
            case playingNameless
            /// macOS refuses AudioSync's Apple Events to it (Automation).
            case denied
        }

        enum Drop: Equatable {
            case stopped, unreadable(Int), playingNameless(Int), quit(Int), denied

            var reason: String {
                switch self {
                case .stopped: return "stopped"
                case .unreadable(let n): return "unreadable x\(n)"
                case .playingNameless(let n): return "playing without a name x\(n)"
                case .quit(let n): return "quit x\(n)"
                case .denied: return "Automation denied"
                }
            }
        }
        /// Why the last call dropped the track shown; nil when it didn't.
        private(set) var dropped: Drop?
        /// Seconds the empty readings behind the last drop spanned; 0 for a drop at the first one.
        private(set) var droppedAfter: TimeInterval = 0

        /// The track to show after a reading: `reading` when it found one.
        /// Else a paused `last` goes at once when its player quit (or is no longer a
        /// candidate), and any `last` when it said it stopped or refuses Apple Events. A paused
        /// `last` stays through any number of unreadable readings, since a
        /// long-paused Spotify answers with errors or an empty name for
        /// minutes; it goes once readings in a row that play something without a
        /// name span `dropSpan` by their `readAt`, and a playing `last` once
        /// empty readings of any kind do.
        mutating func next(reading: Track?, last: Track?, lastPlayerRuns: Bool,
                           lastPlayer: Empty = .unreadable, readAt: TimeInterval = 0) -> Track? {
            dropped = nil
            droppedAfter = 0
            guard reading == nil, let last else {
                inARow = 0
                return reading
            }
            if !lastPlayerRuns && !last.isPlaying {
                dropped = .quit(1)
            } else {
                // A running Spotify that was playing has been read as quit for a moment
                // (debug log, 2026-11-12), so for a playing track that reading counts as empty.
                switch lastPlayerRuns ? lastPlayer : .unreadable {
                case .stopped: dropped = .stopped
                case .denied: dropped = .denied
                case .unreadable, .playingNameless:
                    // A paused track's unreadable reading neither counts nor restarts the count.
                    guard last.isPlaying || lastPlayer == .playingNameless else { return last }
                    if inARow == 0 { firstEmptyAt = readAt }
                    inARow += 1
                    if readAt - firstEmptyAt < Self.dropSpan { return last }
                    dropped = !lastPlayerRuns ? .quit(inARow)
                        : lastPlayer == .playingNameless ? .playingNameless(inARow) : .unreadable(inARow)
                    droppedAfter = readAt - firstEmptyAt
                }
            }
            inARow = 0
            return nil
        }

        mutating func reset() {
            inARow = 0
            dropped = nil
        }
    }

    /// The running apps' bundle IDs, kept on the main thread from macOS's launch
    /// and terminate notices, apart from AppKit so the logic suite can drive it.
    struct RunningPlayers {
        private var ids: Set<String>

        init(_ ids: [String]) { self.ids = Set(ids) }

        func runs(_ bundleID: String) -> Bool { ids.contains(bundleID) }
        mutating func launched(_ bundleID: String?) { if let bundleID { ids.insert(bundleID) } }
        mutating func terminated(_ bundleID: String?) { if let bundleID { ids.remove(bundleID) } }
    }

    /// What one player answered.
    enum Answer {
        case track(Track)
        case empty(EmptyReadings.Empty)
    }

    /// The player seen playing last since the source was chosen: with the
    /// whole system as source its paused track keeps showing (S218).
    struct LastPlayed {
        private(set) var bundleID: String?
        private var source: AudioSource?

        /// Returns whether a new source forgot the player that played last.
        @discardableResult
        mutating func note(source: AudioSource) -> Bool {
            guard source != self.source else { return false }
            self.source = source
            let forgot = bundleID != nil
            bundleID = nil
            return forgot
        }

        /// After a reading: `shown` is the track shown now, `last` the one
        /// before, `dropped` whether the reading dropped `last`.
        mutating func note(shown: Track?, last: Track?, dropped: Bool) {
            if let shown, shown.isPlaying {
                bundleID = shown.bundleID
            } else if dropped, last?.bundleID == bundleID {
                bundleID = nil
            }
        }
    }

    /// The paused track to follow when no player plays: the one of the player
    /// that played last, else, with no such player, the first one read. While
    /// the player that played last gives no track, nothing (its own answer
    /// decides through `EmptyReadings`), so another player's paused track
    /// doesn't take its place.
    static func pausedPick(_ paused: [Track], lastPlayed: String?) -> Track? {
        guard let lastPlayed else { return paused.first }
        return paused.first { $0.bundleID == lastPlayed }
    }

    /// The track shown: a playing Spotify or Music, else `other`, the adapter's player, when it
    /// plays, else a paused one. Without `other` it is what Spotify and Music alone give.
    static func pick(found: Track?, paused: [Track], lastPlayed: String?, other: Track?) -> Track? {
        if let found { return found }
        if let other, other.isPlaying { return other }
        return pausedPick(paused + (other.map { [$0] } ?? []), lastPlayed: lastPlayed)
    }

    /// Whether the adapter's player shows for `source`, as `players(for:)` picks the scripted ones;
    /// Spotify and Music stay with their scripts.
    static func adapterFollows(_ bundleID: String, source: AudioSource) -> Bool {
        guard !supported.contains(bundleID) else { return false }
        switch source {
        case .system: return true
        case .app(let id): return id == bundleID
        case .mix(.only, let ids): return ids.contains(bundleID)
        case .mix(.allExcept, let ids): return !ids.contains(bundleID)
        case .input: return false
        }
    }

    /// The play state a play-pause promises, shown at once (S274): a player
    /// can still read in its old state for a moment after the command returns.
    struct PendingPlayPause {
        /// How long after the command returned a reading of the old state counts as stale.
        static let settle: TimeInterval = 1.5
        private var bundleID: String?
        private var playing = false
        private var until: TimeInterval = 0

        /// A play-pause to `target` returned at `uptime`: the track to show.
        mutating func landed(_ shown: Track?, target: String, at uptime: TimeInterval) -> Track? {
            guard let shown, shown.bundleID == target else { return shown }
            bundleID = target
            playing = !shown.isPlaying
            until = uptime + Self.settle
            return Self.track(shown, playing: playing)
        }

        /// A change notice from `player` at `uptime` names its play state in `info` (S218) for the track shown: the
        /// track to show at once; until a reading started after the notice, a disagreeing one is stale.
        mutating func noticed(_ shown: Track?, player: String, info: [AnyHashable: Any]?,
                              at uptime: TimeInterval) -> Track? {
            guard let shown, shown.bundleID == player, info?["Name"] as? String == shown.title,
                  let state = info?["Player State"] as? String, (state == "Playing") != shown.isPlaying else { return nil }
            // Music's first notice after a play-pause can still name the old state; within the settle time it is stale.
            if bundleID == player, uptime < until, (state == "Playing") != playing { return nil }
            bundleID = player
            playing = !shown.isPlaying
            until = uptime
            return Self.track(shown, playing: playing)
        }

        /// The track to show for a reading started at `readAt`.
        mutating func reconcile(_ reading: Track?, readAt: TimeInterval) -> Track? {
            guard let reading, reading.bundleID == bundleID, readAt < until, reading.isPlaying != playing else {
                bundleID = nil
                return reading
            }
            return Self.track(reading, playing: playing)
        }

        private static func track(_ t: Track, playing: Bool) -> Track {
            Track(bundleID: t.bundleID, appName: t.appName, title: t.title, artist: t.artist, album: t.album,
                  isPlaying: playing, artwork: t.artwork, artPending: t.artPending, position: t.position,
                  playerState: t.playerState, shuffle: t.shuffle, repeatMode: t.repeatMode, songID: t.songID,
                  commands: t.commands)
        }
    }

    enum RepeatMode: Equatable {
        case off, all, one

        /// Music repeats one song too; Spotify's dictionary has only on and off.
        func next(withOne: Bool) -> RepeatMode {
            switch self {
            case .off: return .all
            case .all: return withOne ? .one : .off
            case .one: return .off
            }
        }
    }

    enum Command: Equatable { case playPause, play, next, previous, shuffle(Bool), repeatMode(RepeatMode) }

    /// The shuffle and repeat fields a reading returns, empty for a player
    /// that does not take them.
    static func modes(_ bundleID: String, shuffle: String, repeating: String)
        -> (shuffle: Bool?, repeatMode: RepeatMode?) {
        let repeatModes: [String: RepeatMode] = bundleID == spotify
            ? ["false": .off, "true": .all]
            : ["off": .off, "all": .all, "one": .one]
        return (["true": true, "false": false][shuffle], repeatModes[repeating])
    }

    static func verb(_ command: Command, bundleID: String) -> String {
        switch command {
        case .playPause: return "playpause"
        case .play: return "play"
        case .next: return "next track"
        case .previous: return "previous track"
        case .shuffle(let on):
            return bundleID == spotify ? "set shuffling to \(on)" : "set shuffle enabled to \(on)"
        case .repeatMode(let mode):
            if bundleID == spotify { return "set repeating to \(mode != .off)" }
            return "set song repeat to \(mode)"
        }
    }

    static let spotify = "com.spotify.client"
    static let music = "com.apple.Music"
    static let supported = [spotify, music]

    /// Called on the main queue whenever the track or play state changes.
    var onChange: ((Track?) -> Void)?

    /// Called on the main queue after every reading while polling, with
    /// when that reading started.
    var onReading: ((Date) -> Void)?

    /// Called on the main queue when macOS starts refusing (true) or allows
    /// again (false) AudioSync's Apple Events to a player, by bundle ID: the
    /// user said no to the consent prompt, or turned it off in System Settings
    /// → Privacy & Security → Automation.
    var onAutomationDenied: ((_ bundleID: String, _ denied: Bool) -> Void)?
    /// Called on the main queue with each player's new Automation answer (the Setup window's row).
    var onAutomationVerdict: ((_ bundleID: String, _ verdict: AutomationConsent.Verdict) -> Void)?
    /// False until the user read why Now Playing scripts the players: a
    /// player macOS would still ask about is skipped meanwhile, and
    /// `onPromptHeld` says so (main thread).
    var mayRaisePrompt = true
    var onPromptHeld: (() -> Void)?

    /// errAEEventNotPermitted: the user hasn't allowed Automation for the target.
    static let notPermitted = -1743

    /// errAENoSuchObject (a player open with no current track) and
    /// errAETimeout (a player busy or quitting) both mean "no track this time".
    static func meansNoTrack(_ code: Int?) -> Bool { code == -1728 || code == -1712 }

    /// The debug-log line for a failed script; a refusal is the user's answer, not a fault.
    static func scriptErrorLine(target: String, code: Int?, error: String) -> String {
        code == notPermitted
            ? "[AudioSync] Automation access to \(target) was denied"
            : "[AudioSync] AppleScript error: \(error)"
    }

    /// The players to read (main thread), from `players(for:)`.
    var players = NowPlayingMonitor.supported
    /// The source the adapter's player is checked against (main thread, `adapterFollows`).
    var source: AudioSource = .system
    /// Nil without the bundled adapter: then only Spotify and Music show.
    private let adapter = NowPlayingAdapter.bundled()

    /// The supported players a source follows: whichever plays for the whole
    /// system, the app itself if it is one, only those a mix captures, none for
    /// an input device.
    static func players(for source: AudioSource) -> [String] {
        switch source {
        case .system: supported
        case .app(let id): supported.filter { $0 == id }
        case .mix(.only, let ids): supported.filter { ids.contains($0) }
        case .mix(.allExcept, let ids): supported.filter { !ids.contains($0) }
        case .input: []
        }
    }

    /// Where the players post their change notices; a test hands in its own.
    let noticeCenter: NotificationCenter

    /// Called after the launch log is emptied, since this monitor is built before it.
    func logReaders() {
        DebugTrace.log(adapter == nil ? "Now Playing: no MediaRemote adapter in the bundle, so Spotify and Music only"
                                      : "Now Playing: other players through the MediaRemote adapter")
    }

    init(noticeCenter: NotificationCenter = DistributedNotificationCenter.default()) {
        self.noticeCenter = noticeCenter
        let center = NSWorkspace.shared.notificationCenter
        appObservers.append(center.addObserver(forName: NSWorkspace.didLaunchApplicationNotification,
                                               object: nil, queue: .main) { [weak self] note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            self?.runningPlayers.launched(app?.bundleIdentifier)
        })
        appObservers.append(center.addObserver(forName: NSWorkspace.didTerminateApplicationNotification,
                                               object: nil, queue: .main) { [weak self] note in
            let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication
            self?.runningPlayers.terminated(app?.bundleIdentifier)
        })
    }

    deinit {
        for observer in appObservers { NSWorkspace.shared.notificationCenter.removeObserver(observer) }
    }

    /// Posted by Music and Spotify when their track or play state changes.
    static let changeNotices = [Notification.Name("com.apple.Music.playerInfo"),
                                Notification.Name("com.spotify.client.PlaybackStateChanged")]

    /// Whether the players are read: something shows the track, or Resume
    /// Playback After Sleep is on while streaming, so a sleep finds a reading (S465).
    static func polls(shown: Bool, sending: Bool, casting: Bool, remote: Bool, resumeArmed: Bool) -> Bool {
        shown || sending || casting || remote || resumeArmed
    }

    /// Seconds between readings of the players. A play/pause key goes to the
    /// player, not to AudioSync, so only a reading shows it on the card.
    /// A play state or track change shows through the player's change notice and
    /// the burst after it; the steady poll backs that up and catches the rest.
    static func pollInterval(onScreen: Bool, playerRuns: Bool, bursting: Bool = false) -> TimeInterval {
        onScreen && playerRuns ? (bursting ? 0.1 : 1.0) : 2.0
    }

    // Main thread.
    private var timer: Timer?
    /// The Now Playing card or the menu bar panel is on screen.
    var onScreen = false {
        didSet { retime() }
    }
    private let notices = ChangeNotices()
    /// A change notice came in while a reading was under way, which may have read the player before it.
    private var readAgain = false
    private var burst = NoticeBurst()
    /// True while polling; a stopped monitor's last track may be stale.
    var isRunning: Bool { timer != nil }
    /// When polling started; nil while stopped.
    private(set) var startedAt: Date?
    /// The players were read since polling started, so `track` is current
    /// (until then it is the one from before).
    private(set) var hasReading = false
    /// The track shown; a short run of empty readings keeps it (`EmptyReadings`).
    private(set) var track: Track?
    /// The latest reading since polling started, with its fresh position;
    /// `track` keeps the position of the last change.
    private(set) var reading: Track?
    private var refreshing = false
    private var holding = false
    private var emptyReadings = EmptyReadings()
    private var played = LastPlayed()
    private var pending = PendingPlayPause()
    // Off the main thread the running-app list has missed a running Spotify (debug log, 2026-11-16).
    private var runningPlayers = RunningPlayers(NSWorkspace.shared.runningApplications.compactMap(\.bundleIdentifier))
    private var appObservers: [NSObjectProtocol] = []
    /// The player seen playing last since the source was chosen (`LastPlayed`).
    var lastPlayedBundleID: String? { played.bundleID }

    /// The source changed (main thread). Returns whether that forgot the
    /// player that played last, so what receivers show needs deciding again.
    @discardableResult
    func noteSource(_ source: AudioSource) -> Bool {
        played.note(source: source)
    }

    // Scripts queue only.
    private let scripts = DispatchQueue(label: "io.github.yassersutojoyo.audiosync.nowplaying")
    private let adapterSends = DispatchQueue(label: "io.github.yassersutojoyo.audiosync.nowplaying.adapter")
    private var adapterArt = NowPlayingAdapter.ArtTries()
    private var artworkCache = ArtCache<NSImage>()      // "bundleID|title|album" or cover URL → image
    private var aheadOf: String?                         // the song whose next covers were read
    private var artRead = ArtRead()
    private var artFetches = ArtFetches()
    private var artLogged = ""
    private var lastCode: Int?                           // the last script's error number, nil when it ran
    private let commandLock = NSLock()
    private var commandsQueued = 0                       // under commandLock: commands not yet started
    private var denied: Set<String> = []                 // players refusing our Apple Events
    private var modeTerms: [String: Bool] = [:]          // whether a player's reading compiles with the mode terms
    private var compiled: [String: NSAppleScript] = [:]  // scripts run every reading, by source
    private lazy var consent: AutomationConsent = {
        let consent = AutomationConsent(queue: self.scripts) { app, mayPrompt, done in
            DispatchQueue.global(qos: .userInitiated).async { done(NowPlayingMonitor.sendConsentEvent(app, mayPrompt: mayPrompt)) }
        }
        consent.onVerdict = { [weak self] app, verdict in
            DebugTrace.log("Now Playing: AudioSync's control of \(app) is \(verdict)")
            guard let self else { return }
            self.noteRefusal(app, verdict == .denied)
            DispatchQueue.main.async {
                self.onAutomationVerdict?(app, verdict)
                if self.isRunning { self.refresh() }
            }
        }
        return consent
    }()

    func startWatching() {
        guard timer == nil else { return }
        startedAt = Date()
        hasReading = false
        emptyReadings.reset()
        refresh()
        schedule()
        notices.posted = { [weak self] notice in
            guard let self else { return }
            let shown = self.onScreen ? self.track?.isPlaying : nil
            let uptime = ProcessInfo.processInfo.systemUptime
            if self.burst.notice(shownPlaying: shown, at: uptime) {
                DebugTrace.log("Now Playing: a player's change notice; reading every 0.1 s until its play state changes")
                self.retime()
            }
            let player = notice.name.rawValue.hasPrefix(NowPlayingMonitor.spotify) ? NowPlayingMonitor.spotify : NowPlayingMonitor.music
            if let noticed = self.pending.noticed(self.track, player: player, info: notice.userInfo, at: uptime) {
                DebugTrace.log("Now Playing: \(noticed.appName)'s change notice says \(noticed.isPlaying ? "playing" : "paused")")
                self.publish(noticed, reading: false)
            }
            if self.refreshing { self.readAgain = true } else { self.refresh() }
        }
        for name in Self.changeNotices {
            // AppKit holds distributed notices back while AudioSync isn't the active app, which it seldom is.
            if let center = noticeCenter as? DistributedNotificationCenter {
                center.addObserver(notices, selector: #selector(ChangeNotices.post), name: name, object: nil,
                                   suspensionBehavior: .deliverImmediately)
            } else {
                noticeCenter.addObserver(notices, selector: #selector(ChangeNotices.post), name: name, object: nil)
            }
        }
    }

    func stopWatching() {
        noticeCenter.removeObserver(notices)
        readAgain = false
        burst = NoticeBurst()
        timer?.invalidate()
        timer = nil
        startedAt = nil
        hasReading = false
        reading = nil
    }

    private func schedule() {
        let interval = Self.pollInterval(onScreen: onScreen, playerRuns: track != nil, bursting: burst.running)
        timer = Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { [weak self] _ in self?.refresh() }
    }

    /// Main thread. Restarts a running poll whose interval no longer fits.
    private func retime() {
        guard let timer,
              timer.timeInterval != Self.pollInterval(onScreen: onScreen, playerRuns: track != nil, bursting: burst.running)
        else { return }
        timer.invalidate()
        schedule()
    }

    /// The player `send` drives now, by bundle ID: the one read, else the
    /// first supported player that runs; nil for none (main thread).
    var controlledBundleID: String? { track?.bundleID ?? candidates().first(where: { runningPlayers.runs($0) }) }

    func send(_ command: Command) {
        guard let bundleID = controlledBundleID else { return }
        // A player read through the adapter gets only the commands it reports, never an Apple event.
        let adapterCommand: Int?
        if let t = track, t.bundleID == bundleID, t.commands != nil {
            guard adapter != nil, let id = NowPlayingAdapter.commandID(command, of: t) else { return }
            adapterCommand = id
        } else {
            adapterCommand = nil
        }
        let verb = Self.verb(command, bundleID: bundleID)
        commandLock.lock()
        commandsQueued += 1
        commandLock.unlock()
        // An adapter command doesn't wait behind a reading of up to 3 s on the scripts queue.
        (adapterCommand == nil ? scripts : adapterSends).async { [weak self] in
            guard let self else { return }
            self.commandLock.lock()
            self.commandsQueued -= 1
            self.commandLock.unlock()
            let landed: Bool
            if let adapterCommand {
                landed = self.adapter?.run(["send", String(adapterCommand)]) != nil
            } else {
                guard self.consent.mayCommand(bundleID) else {
                    DebugTrace.log("Now Playing: dropped a command to \(bundleID), which AudioSync may not control yet")
                    return
                }
                landed = self.run(target: bundleID, command: true, """
                    with timeout of 2 seconds
                        if application id "\(bundleID)" is running then
                            tell application id "\(bundleID)" to \(verb)
                        end if
                    end timeout
                    """) != nil
            }
            DispatchQueue.main.async {
                if command == .playPause, landed {
                    let uptime = ProcessInfo.processInfo.systemUptime
                    self.publish(self.pending.landed(self.track, target: bundleID, at: uptime), reading: false)
                }
                self.refresh()
            }
        }
    }

    /// Main thread. Skipped while the previous refresh is still running.
    func refresh() {
        guard !refreshing else { return }
        refreshing = true
        let candidates = candidates()
        let lastPlayed = played.bundleID
        let startedAt = Date()
        let mayAsk = mayRaisePrompt
        let running = runningPlayers
        let source = self.source
        scripts.async { [weak self] in
            guard let self else { return }
            // Here, not on main: a refresh queued behind a slow command reads after it landed.
            let readAt = ProcessInfo.processInfo.systemUptime
            var found: Track?
            var paused: [Track] = []
            var empties: [String: EmptyReadings.Empty] = [:]
            var held = false
            for bundleID in candidates {
                switch self.consent.step(bundleID, running: running.runs(bundleID), mayAsk: mayAsk) {
                case .read: break
                case .wait: continue
                case .hold:
                    held = true
                    continue
                case .refused:
                    empties[bundleID] = .denied
                    continue
                }
                switch self.query(bundleID) {
                case .track(let t):
                    if t.isPlaying { found = t } else { paused.append(t) }
                case .empty(let e): empties[bundleID] = e
                }
                if found != nil { break }
            }
            let other = found == nil ? self.adapterReading(source: source) : nil
            var next = Self.pick(found: found, paused: paused, lastPlayed: lastPlayed, other: other)
            if var t = next, t.commands == nil {
                (t.artwork, t.artPending) = self.artwork(for: t)
                next = t
                self.scripts.async { [t] in self.readAhead(after: t) }
            }
            DispatchQueue.main.async {
                self.refreshing = false
                if held != self.holding {
                    self.holding = held
                    DebugTrace.log("Now Playing: \(held ? "holding" : "no longer holding") a player's reading "
                                   + "for the Automation explanation")
                }
                if held { self.onPromptHeld?() }
                if self.isRunning { self.reading = next }
                let promised = self.pending.reconcile(next, readAt: readAt)
                let last = self.track
                let lastIsCandidate = last.map { self.candidates().contains($0.bundleID) } ?? false
                let lastRuns = last.map { self.runningPlayers.runs($0.bundleID) } ?? false
                let lastPlayerRuns = lastIsCandidate && lastRuns
                let lastPlayer = last.flatMap { empties[$0.bundleID] } ?? .unreadable
                let shown = self.emptyReadings.next(reading: promised, last: last, lastPlayerRuns: lastPlayerRuns,
                                                    lastPlayer: lastPlayer, readAt: readAt)
                if let drop = self.emptyReadings.dropped, let last {
                    DebugTrace.log("Now Playing: dropped \(last.appName)'s track (\(drop.reason)) after "
                                   + String(format: "%.1f s", self.emptyReadings.droppedAfter)
                                   + "; read: \(empties[last.bundleID].map { "\($0)" } ?? "none")"
                                   + ", candidate: \(lastIsCandidate), running: \(lastRuns)"
                                   + ", was playing: \(last.isPlaying)")
                }
                self.played.note(shown: shown, last: last, dropped: self.emptyReadings.dropped != nil)
                self.publish(shown, reading: true)
                if self.burst.read(playing: next?.isPlaying, at: ProcessInfo.processInfo.systemUptime) { self.retime() }
                if self.isRunning { self.onReading?(startedAt) }
                if self.readAgain {
                    self.readAgain = false
                    self.refresh()
                }
            }
        }
    }

    /// `reading`: what reading the players found. The first reading since
    /// polling started is news even when the track didn't change: it makes
    /// `track` current.
    private func publish(_ found: Track?, reading: Bool) {
        let first = reading && isRunning && !hasReading
        if first { hasReading = true }
        let next = found.map { ArtHold.keepingArt(of: track, in: $0) }
        guard next != track || first || Position.jumped(from: track?.position, to: next?.position) else { return }
        track = next
        retime()
        onChange?(next)
    }

    // MARK: - Scripting (scripts queue)

    private func candidates() -> [String] { players }

    /// Gets the player's name. `mayPrompt`: waits up to `AutomationConsent.sendTimeout` for the user to answer
    /// macOS's prompt; otherwise macOS answers -1744 instead of prompting.
    private static func sendConsentEvent(_ bundleID: String, mayPrompt: Bool) -> Int {
        // Spotify 1.3.9 leaves an event addressed by bundle ID unanswered and answers the same event addressed by pid.
        guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).first(where: { !$0.isTerminated })
        else { return -600 }
        let target = NSAppleEventDescriptor(processIdentifier: app.processIdentifier)
        let event = NSAppleEventDescriptor(eventClass: AEEventClass(kAECoreSuite), eventID: AEEventID(kAEGetData),
                                           targetDescriptor: target, returnID: AEReturnID(kAutoGenerateReturnID),
                                           transactionID: AETransactionID(kAnyTransactionID))
        guard let name = NSAppleEventDescriptor.record().coerce(toDescriptorType: DescType(typeObjectSpecifier)) else { return -1 }
        name.setDescriptor(NSAppleEventDescriptor(typeCode: OSType(cProperty)), forKeyword: AEKeyword(keyAEDesiredClass))
        name.setDescriptor(NSAppleEventDescriptor(enumCode: OSType(formPropertyID)), forKeyword: AEKeyword(keyAEKeyForm))
        name.setDescriptor(NSAppleEventDescriptor(typeCode: OSType(pName)), forKeyword: AEKeyword(keyAEKeyData))
        name.setDescriptor(NSAppleEventDescriptor.null(), forKeyword: AEKeyword(keyAEContainer))
        event.setParam(name, forKeyword: AEKeyword(keyDirectObject))
        do {
            // 0x20000: kAEDoNotPromptForUserConsent.
            let quiet: NSAppleEventDescriptor.SendOptions = [.waitForReply, .neverInteract, NSAppleEventDescriptor.SendOptions(rawValue: 0x0002_0000)]
            let reply = try event.sendEvent(options: mayPrompt ? [.waitForReply, .canInteract] : quiet,
                                            timeout: mayPrompt ? AutomationConsent.sendTimeout : AutomationConsent.quietTimeout)
            return Int(reply.paramDescriptor(forKeyword: AEKeyword(keyErrorNumber))?.int32Value ?? 0)
        } catch {
            return (error as NSError).code
        }
    }

    /// The player's state, track, shuffle and repeat, and position in one script. `modes`: with the
    /// shuffle and repeat terms, which a player lacking them fails to compile.
    static func readingScript(_ bundleID: String, modes: Bool) -> String {
        // Fields joined by a separator that never appears in metadata.
        let sep = "\u{1F}"
        // Spotify's duration is in ms, Music's in seconds. Whole ms avoid the locale's decimal
        // separator; rounding outside the tell block keeps scripting additions away from the player.
        let durationToMs = bundleID == spotify ? 1 : 1000
        // Spotify says whether the track takes shuffle and repeat; Music always does.
        let (shuffle, repeating) = bundleID == spotify
            ? ("if shuffling enabled then set sh to shuffling as string",
               "if repeating enabled then set rp to repeating as string")
            : ("set sh to shuffle enabled as string", "set rp to song repeat as string")
        let modeLines = modes ? "try\n\(shuffle)\nend try\ntry\n\(repeating)\nend try" : ""
        return """
            with timeout of 2 seconds
                if application id "\(bundleID)" is not running then return "stopped"
                tell application id "\(bundleID)"
                    set s to player state as string
                    if s is "stopped" then return s
                    set t to current track
                    set trackText to s & "\(sep)" & (name of t) & "\(sep)" & (artist of t) & "\(sep)" & (album of t)
                    set i to ""
                    try
                        set i to (id of t) as string
                    end try
                    set sh to ""
                    set rp to ""
                    \(modeLines)
                    set trackText to trackText & "\(sep)" & i & "\(sep)" & sh & "\(sep)" & rp
                    set p to missing value
                    set d to missing value
                    try
                        set p to player position
                        set d to duration of t
                    end try
                end tell
                set timing to ""
                try
                    set timing to "\(sep)" & ((round (p * 1000)) as string) & "\(sep)" & ((round (d * \(durationToMs))) as string)
                end try
                return trackText & timing
            end timeout
            """
    }

    private func query(_ bundleID: String) -> Answer {
        if modeTerms[bundleID] == nil {
            var error: NSDictionary?
            let compiles = NSAppleScript(source: Self.readingScript(bundleID, modes: true))?.compileAndReturnError(&error) ?? false
            modeTerms[bundleID] = compiles
            if !compiles {
                DebugTrace.log("Now Playing: \(bundleID) lacks the shuffle or repeat terms, "
                               + "so those buttons stay hidden: \(error.map { "\($0)" } ?? "")")
            }
        }
        let script = Self.readingScript(bundleID, modes: modeTerms[bundleID] == true)
        // Stamped before the script runs: a reply can take up to 2 s, and a later stamp would let
        // a "playing" read just before a pause look current to the capture watch (S335).
        let readAt = ProcessInfo.processInfo.systemUptime
        guard let result = run(target: bundleID, keep: true, script)?.stringValue else {
            return .empty(denied.contains(bundleID) ? .denied : .unreadable)
        }
        if result == "stopped" { return .empty(.stopped) }
        let parts = result.components(separatedBy: "\u{1F}")
        guard parts.count >= 7, !parts[1].isEmpty else {
            return .empty(parts[0] == "playing" ? .playingNameless : .unreadable)
        }
        let appName = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).first?.localizedName
            ?? bundleID
        let isPlaying = parts[0] == "playing"
        let modes = Self.modes(bundleID, shuffle: parts[5], repeating: parts[6])
        var position: Position?
        if parts.count >= 9, let elapsedMs = Int(parts[7]), let lengthMs = Int(parts[8]), lengthMs > 0 {
            position = Position(elapsed: Double(min(max(0, elapsedMs), lengthMs)) / 1000,
                                length: Double(lengthMs) / 1000, readAt: readAt, playing: isPlaying)
        }
        return .track(Track(bundleID: bundleID, appName: appName, title: parts[1], artist: parts[2],
                            album: parts[3], isPlaying: isPlaying, artwork: nil, position: position,
                            playerState: ExplicitPause.playerState(parts[0]),
                            shuffle: modes.shuffle, repeatMode: modes.repeatMode, songID: parts[4]))
    }

    /// The adapter's player when it shows for `source`, with its cover; nil without the adapter or
    /// when it reads nothing (scripts queue).
    private func adapterReading(source: AudioSource) -> Track? {
        guard let adapter else { return nil }
        if case .input = source { return nil }
        let readAt = ProcessInfo.processInfo.systemUptime
        guard let output = adapter.run(["get", "--now", "--no-artwork"]),
              let read = NowPlayingAdapter.reading(output, readAt: readAt, appName: { id in
                  NSRunningApplication.runningApplications(withBundleIdentifier: id).first?.localizedName ?? id
              }),
              Self.adapterFollows(read.track.bundleID, source: source)
        else { return nil }
        var t = read.track
        let key = "\(t.bundleID)|\(t.title)|\(t.artist)|\(t.album)"
        let cached = artworkCache.image(track: key, address: nil)
        t.artwork = cached
        // The cover is several hundred KB of base64, so it is read only for a new item.
        if adapterArt.wants(key, cached: cached != nil), let withArt = adapter.run(["get"]),
           let again = NowPlayingAdapter.reading(withArt, readAt: readAt, appName: { $0 }),
           again.track.bundleID == t.bundleID, again.track.title == t.title,
           let art = again.art, let image = Self.cover(art) {
            artworkCache.store(image, track: key, address: nil)
            t.artwork = image
        }
        return t
    }

    /// The track's cover, and whether one is still on its way.
    private func artwork(for t: Track) -> (NSImage?, Bool) {
        let key = "\(t.bundleID)|\(t.title)|\(t.album)"
        let song = "\(t.appName) song \(t.songID)"
        let asked = artRead.ask(title: t.title, album: t.album)
        if asked { artLog("Now Playing art: \(song) asked") }
        if let cached = artworkCache.image(track: key, address: nil) {
            if asked { artLog("Now Playing art: \(song) cache hit, \(Self.pixels(cached))") }
            return (cached, false)
        }
        if t.bundleID == Self.spotify {
            guard !artFetches.isFetching(key) else { return (nil, true) }
            // Spotify hands out a URL; fetch it, then fill the track in later.
            let script = """
                with timeout of 2 seconds
                    if application id "\(t.bundleID)" is running then
                        tell application id "\(t.bundleID)" to return artwork url of current track
                    end if
                end timeout
                """
            if let s = run(target: t.bundleID, script)?.stringValue, let url = URL(string: s), url.scheme == "https" {
                if let cached = artworkCache.image(track: key, address: s) {
                    artworkCache.store(cached, track: key, address: s)
                    artLog("Now Playing art: \(song) cache hit by cover address, \(Self.pixels(cached))")
                    return (cached, false)
                }
                artLog("Now Playing art: \(song) miss, fetching its cover address")
                artFetches.start(key)
                // A stalled fetch would hold the song's later readings off until URLSession's 60 s default.
                let fetch = URLSession.shared.dataTask(with: URLRequest(url: url, timeoutInterval: ArtFetches.timeout)) { [weak self] data, _, _ in
                    guard let self else { return }
                    guard let data, let image = Self.cover(data) else {
                        DebugTrace.log("Now Playing art: \(song) fetch gave no picture")
                        self.scripts.async { self.artFetches.ended(key) }
                        DispatchQueue.main.async {
                            guard let given = ArtHold.gaveUp(self.track, on: t) else { return }
                            self.track = given
                            self.onChange?(given)
                        }
                        return
                    }
                    DebugTrace.log("Now Playing art source: \(Self.sourcePixels(data)) from \(t.bundleID), \(song)")
                    DebugTrace.log("Now Playing art: \(song) fetched, \(Self.pixels(image)), \(data.count) bytes")
                    self.scripts.async {
                        self.artworkCache.store(image, track: key, address: s)
                        self.artFetches.ended(key)
                    }
                    DispatchQueue.main.async {
                        guard var current = self.track, current.bundleID == t.bundleID,
                              current.title == t.title, current.album == t.album else {
                            DebugTrace.log("Now Playing art: \(song) fetch came after the song changed, not shown")
                            return
                        }
                        current.artwork = image
                        self.publish(current, reading: false)
                    }
                }
                fetch.resume()
                return (nil, true)
            }
            artLog("Now Playing art: \(song) miss, Spotify gave no cover address")
            return (nil, false)
        }
        let now = ProcessInfo.processInfo.systemUptime
        guard artRead.mayRead(at: now) else { return (nil, true) }
        if artRead.refused { artLog("Now Playing art: \(song) re-read from the player") }
        let script = """
            with timeout of 2 seconds
                if application id "\(t.bundleID)" is running then
                    tell application id "\(t.bundleID)"
                        set s to current track
                        return {name of s, album of s, raw data of artwork 1 of s}
                    end tell
                end if
            end timeout
            """
        guard let reply = run(target: t.bundleID, script), reply.numberOfItems == 3,
              let title = reply.atIndex(1)?.stringValue, let album = reply.atIndex(2)?.stringValue,
              let data = reply.atIndex(3)?.data, let image = Self.cover(data) else {
            artLog("Now Playing art: \(song) miss, the player gave no cover")
            return (nil, false)
        }
        guard artRead.accepts(read: (title, album), print: ArtRead.fingerprint(data), at: now) else {
            artLog("Now Playing art: \(song) read \(data.count) bytes "
                   + ((title, album) == (t.title, t.album)
                      ? "refused, a recent song's cover; re-read in \(Int(ArtRead.reread)) s"
                      : "of another song, held"))
            return (nil, true)
        }
        artLog("Now Playing art source: \(Self.sourcePixels(data)) from \(t.bundleID), \(song)")
        artLog("Now Playing art: \(song) read from the player, \(Self.pixels(image)), \(data.count) bytes")
        artworkCache.store(image, track: key, address: nil)
        return (image, false)
    }

    /// Scripts queue: one debug line, skipped when it repeats the last, as a reading every poll would.
    private func artLog(_ line: @autoclosure () -> String) {
        guard DebugTrace.enabled else { return }
        let text = line()
        guard text != artLogged else { return }
        artLogged = text
        DebugTrace.log(text)
    }

    static func pixels(_ image: NSImage) -> String {
        image.representations.first.map { "\($0.pixelsWide)x\($0.pixelsHigh) px" } ?? "no pixels"
    }

    /// `data`'s pixel size as the player handed it over, before `cover` scales it.
    static func sourcePixels(_ data: Data) -> String {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
              let width = properties[kCGImagePropertyPixelWidth] as? Int,
              let height = properties[kCGImagePropertyPixelHeight] as? Int
        else { return "unknown size" }
        return "\(width)x\(height)"
    }

    /// `data`'s picture, decoded now: an image made from data decodes on its first draw, which on a
    /// song change lands on the main thread in the frame the sweep starts.
    static func cover(_ data: Data) -> NSImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil),
              // At most 1000 px a side keeps the cache's bitmaps near 4 MB each; receivers get the same image.
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                  kCGImageSourceShouldCacheImmediately: true,
                  kCGImageSourceCreateThumbnailFromImageAlways: true,
                  kCGImageSourceCreateThumbnailWithTransform: true,
                  kCGImageSourceThumbnailMaxPixelSize: 1000,
              ] as CFDictionary)
        else { return nil }
        // One bitmap of exactly the decoded pixels, so no view draws or keeps a larger copy (S468).
        let cover = NSImage(size: NSSize(width: image.width, height: image.height))
        cover.addRepresentation(NSBitmapImageRep(cgImage: image))
        if let bands = CoverBands.measure(image) { CoverBands.record(bands, for: cover) }
        CoverFrame.record(image, for: cover)
        return cover
    }

    /// Finds where `t` sits in Music's playlist, once per song, then reads the next covers (S462).
    private func readAhead(after t: Track) {
        let key = "\(t.bundleID)|\(t.title)|\(t.album)"
        guard ArtAhead.reads(bundleID: t.bundleID, shuffle: t.shuffle), key != aheadOf else { return }
        aheadOf = key
        let sep = "\u{1F}"
        let place = """
            with timeout of 2 seconds
                if application id "\(t.bundleID)" is running then
                    tell application id "\(t.bundleID)" to return ((index of current track) as string) & "\(sep)" & ((count of tracks of current playlist) as string)
                end if
            end timeout
            """
        let parts = run(target: t.bundleID, place)?.stringValue?.components(separatedBy: sep) ?? []
        guard aheadGoesOn(t), parts.count == 2, let current = Int(parts[0]), let total = Int(parts[1]) else { return }
        let positions = ArtAhead.positions(after: current, of: total, repeatMode: t.repeatMode)
        if !positions.isEmpty { scripts.async { self.readCover(after: t, key: key, positions: positions[...]) } }
    }

    /// One cover per turn of the scripts queue, so a command waits behind one read at most.
    private func readCover(after t: Track, key: String, positions: ArraySlice<Int>) {
        guard key == aheadOf, let position = positions.first,
              artworkCache.count <= type(of: artworkCache).limit else { return }
        let skip = ArtAhead.cached(artworkCache, bundleID: t.bundleID).map {
            "\"" + $0.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"") + "\""
        }
        let cover = """
            with timeout of 2 seconds
                if application id "\(t.bundleID)" is not running then return {}
                tell application id "\(t.bundleID)"
                    set s to track \(position) of current playlist
                    set n to name of s
                    set a to album of s
                    considering case
                        if (n & "|" & a) is in {\(skip.joined(separator: ", "))} then return {}
                    end considering
                    try
                        return {n, a, raw data of artwork 1 of s, (id of s) as string}
                    on error number e
                        if e is -1712 then error number e
                    end try
                    return {}
                end tell
            end timeout
            """
        if let song = run(target: t.bundleID, cover), song.numberOfItems == 4,
           let title = song.atIndex(1)?.stringValue, let album = song.atIndex(2)?.stringValue,
           let data = song.atIndex(3)?.data, let image = Self.cover(data) {
            if artRead.isStale(print: ArtRead.fingerprint(data), for: (title, album)) {
                artLog("Now Playing art: \(t.appName) song \(song.atIndex(4)?.stringValue ?? "") read ahead, "
                       + "\(data.count) bytes, refused, a recent song's cover")
            } else {
                ArtAhead.warm(&artworkCache, bundleID: t.bundleID, songs: [(title, album, image)])
                artRead.kept(print: ArtRead.fingerprint(data), title: title, album: album)
                artLog("Now Playing art source: \(Self.sourcePixels(data)) from \(t.bundleID), "
                       + "\(t.appName) song \(song.atIndex(4)?.stringValue ?? "")")
                artLog("Now Playing art: \(t.appName) song \(song.atIndex(4)?.stringValue ?? "") read ahead, "
                       + "\(Self.pixels(image)), \(data.count) bytes")
            }
        }
        if aheadGoesOn(t), positions.count > 1 {
            scripts.async { self.readCover(after: t, key: key, positions: positions.dropFirst()) }
        }
    }

    /// Scripts queue, right after a read-ahead script: whether the next one may run.
    private func aheadGoesOn(_ t: Track) -> Bool {
        commandLock.lock()
        let queued = commandsQueued
        commandLock.unlock()
        switch ArtAhead.step(code: lastCode, commandsQueued: queued) {
        case .next: return true
        case .stop: return false
        case .timedOut:
            DebugTrace.log("Now Playing: \(t.appName) took over 2 s on the read-ahead, so the next covers are not read")
            return false
        }
    }

    /// Runs `source`, which talks to the player `target`, and reports when
    /// macOS starts or stops refusing AudioSync's Apple Events to it.
    /// `command`: a button press, whose timeout is a real failure worth logging.
    /// `keep`: the script runs every reading, so it is compiled once and kept.
    private func run(target: String, command: Bool = false, keep: Bool = false, _ source: String) -> NSAppleEventDescriptor? {
        var error: NSDictionary?
        let script = compiled[source] ?? NSAppleScript(source: source)
        if keep { compiled[source] = script }
        let result = script?.executeAndReturnError(&error)
        let code = error?[NSAppleScript.errorNumber] as? Int
        if let error, command || !Self.meansNoTrack(code) {
            DebugTrace.log(Self.scriptErrorLine(target: target, code: code, error: "\(error)"))
        }
        consent.noted(target, code: error == nil ? 0 : code ?? -1)
        lastCode = error == nil ? nil : code ?? -1
        return error == nil ? result : nil
    }

    /// Scripts queue: macOS refuses (or allows again) AudioSync's Apple Events to `target`.
    private func noteRefusal(_ target: String, _ refused: Bool) {
        let changed = refused ? denied.insert(target).inserted : denied.remove(target) != nil
        if changed {
            DispatchQueue.main.async { [weak self] in self?.onAutomationDenied?(target, refused) }
        }
    }
}

/// The selector target for the players' change notices: only the selector form of
/// `DistributedNotificationCenter` can ask for delivery while the app is inactive.
private final class ChangeNotices: NSObject {
    var posted: (Notification) -> Void = { _ in }
    @objc func post(_ notice: Notification) { posted(notice) }
}

/// A cover as the Now Playing card shows it, the rule of `framed_cover` in desktop/src/now_playing_card.rs:
/// the whole picture (its longer side cut evenly to at most 4 times its shorter) scaled to fit a square,
/// centred over a copy enlarged 1.2 times past covering the square, blurred by 0.08 of its side,
/// saturated 1.15 times and 0.75 opaque on white, or black in dark mode. Made where the cover is decoded,
/// off the main thread, for both looks, so a song change only looks the frames up.
enum CoverFrame {
    /// The main window's widest cover, its 280 pt column less 14 pt each side, at 2x.
    static let side = Int(MainColumns.wide - 28) * 2
    static let limit = 40

    private struct Entry {
        weak var image: AnyObject?
        let light: CGImage
        let dark: CGImage
    }
    private static let lock = NSLock()
    private static var entries: [Entry] = []

    static func record(_ picture: CGImage, for image: AnyObject) {
        guard let frames = framed(picture, side: side) else { return }
        lock.lock()
        defer { lock.unlock() }
        entries.removeAll { $0.image == nil || $0.image === image }
        entries.append(Entry(image: image, light: frames.light, dark: frames.dark))
        if entries.count > limit { entries.removeFirst(entries.count - limit) }
    }

    static func frame(of image: AnyObject, dark: Bool) -> CGImage? {
        lock.lock()
        defer { lock.unlock() }
        return entries.last { $0.image === image }.map { dark ? $0.dark : $0.light }
    }

    static func framed(_ image: CGImage, side: Int) -> (light: CGImage, dark: CGImage)? {
        let longest = max(min(image.width, image.height), 1) * 4
        let width = min(image.width, longest), height = min(image.height, longest)
        guard side > 0,
              let picture = image.cropping(to: CGRect(x: (image.width - width) / 2, y: (image.height - height) / 2,
                                                      width: width, height: height))
        else { return nil }
        // The fill is made 32 px a side: its blur leaves nothing finer.
        let cells: CGFloat = 32
        let enlarged = CIImage(cgImage: picture).applyingFilter("CILanczosScaleTransform", parameters: [
            kCIInputScaleKey: cells / CGFloat(min(width, height)) * 1.2, kCIInputAspectRatioKey: 1,
        ])
        let fill = enlarged
            .transformed(by: CGAffineTransform(translationX: (cells - enlarged.extent.width) / 2 - enlarged.extent.minX,
                                               y: (cells - enlarged.extent.height) / 2 - enlarged.extent.minY))
            .clampedToExtent()
            .applyingGaussianBlur(sigma: Double(cells) * 0.08)
            .applyingFilter("CIColorControls", parameters: [kCIInputSaturationKey: 1.15])
        guard let blur = renderer.createCGImage(fill, from: CGRect(x: 0, y: 0, width: cells, height: cells))
        else { return nil }
        let length = CGFloat(side), longer = CGFloat(max(width, height))
        let fit = CGSize(width: max(1, (CGFloat(width) * length / longer).rounded()),
                         height: max(1, (CGFloat(height) * length / longer).rounded()))
        let place = CGRect(x: ((length - fit.width) / 2).rounded(.down), y: ((length - fit.height) / 2).rounded(.down),
                           width: fit.width, height: fit.height)
        func drawn(dark: Bool) -> CGImage? {
            guard let space = CGColorSpace(name: CGColorSpace.sRGB),
                  let context = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
                                          space: space, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
            else { return nil }
            let square = CGRect(x: 0, y: 0, width: length, height: length)
            context.setFillColor(CGColor(gray: dark ? 0 : 1, alpha: 1))
            context.fill(square)
            context.interpolationQuality = .high
            context.setAlpha(0.75)
            context.draw(blur, in: square)
            context.setAlpha(1)
            context.draw(picture, in: place)
            return context.makeImage()
        }
        guard let light = drawn(dark: false), let dark = drawn(dark: true) else { return nil }
        return (light, dark)
    }

    private static let renderer = CIContext()
}

/// A cover's top, middle and bottom colours, measured where it is decoded, off the main thread:
/// each song of an album is its own image of the same picture, so a song change measured it again (S467).
enum CoverBands {
    private struct Entry {
        weak var image: AnyObject?
        let bands: [CGColor]
    }
    static let limit = 40
    private static let lock = NSLock()
    private static var entries: [Entry] = []

    static func record(_ bands: [CGColor], for image: AnyObject) {
        lock.lock()
        defer { lock.unlock() }
        entries.removeAll { $0.image == nil || $0.image === image }
        entries.append(Entry(image: image, bands: bands))
        if entries.count > limit { entries.removeFirst(entries.count - limit) }
    }

    static func bands(of image: AnyObject) -> [CGColor]? {
        lock.lock()
        defer { lock.unlock() }
        return entries.last { $0.image === image }?.bands
    }

    /// `image` drawn into a 1 x 3 bitmap, top band first.
    static func measure(_ image: CGImage) -> [CGColor]? {
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: 1, height: 3, bitsPerComponent: 8, bytesPerRow: 4, space: space,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        context.interpolationQuality = .high
        context.draw(image, in: CGRect(x: 0, y: 0, width: 1, height: 3))
        guard let data = context.data else { return nil }
        let pixels = data.bindMemory(to: UInt8.self, capacity: 12)
        return (0..<3).map { row in
            let channel = { (offset: Int) in CGFloat(pixels[row * 4 + offset]) / 255 }
            return CGColor(srgbRed: channel(0), green: channel(1), blue: channel(2), alpha: channel(3))
        }
    }
}

/// Spotify covers being fetched, by song, so the readings made while one is on its way start no second fetch (S468).
struct ArtFetches {
    /// A fetch's own timeout, and the longest a song change waits for its cover (`ArtHold.limit`).
    static let timeout: TimeInterval = 4
    private var songs: Set<String> = []

    func isFetching(_ song: String) -> Bool { songs.contains(song) }

    /// False when `song`'s cover is already on its way.
    @discardableResult
    mutating func start(_ song: String) -> Bool { songs.insert(song).inserted }

    mutating func ended(_ song: String) { _ = songs.remove(song) }
}

/// A cover for the receivers waits until the main window's slide of the new song has ended,
/// and is dropped when newer track info or another cover went to the same sender first (S468).
struct ArtPushDelay {
    private(set) var turn = 0

    /// How long a cover waits, `sinceSongShown` seconds after the window slid another song in; nil for no slide.
    static func wait(sinceSongShown: TimeInterval?, reduceMotion: Bool = false) -> TimeInterval {
        guard let since = sinceSongShown else { return 0 }
        return max(0, TrackSlide.seconds(.window, reduceMotion: reduceMotion) - since)
    }

    /// Track info or a cover went to the sender; returns the turn a waiting cover must still hold.
    mutating func sent() -> Int {
        turn += 1
        return turn
    }

    func isCurrent(_ asked: Int) -> Bool { asked == turn }
}

/// Covers already loaded, by track and by the cover's address, so the next
/// song of an album shows the cover it shares at once (S460).
struct ArtCache<Image> {
    static var limit: Int { 32 }
    private var images: [String: Image] = [:]
    var count: Int { images.count }
    var keys: [String] { Array(images.keys) }

    func image(track: String, address: String?) -> Image? {
        images[track] ?? address.flatMap { images[$0] }
    }

    mutating func store(_ image: Image, track: String, address: String?) {
        if images.count > Self.limit { images.removeAll() }
        images[track] = image
        if let address { images[address] = image }
    }
}

/// Music can keep handing out a recent song's cover for a streamed song, even 30 s after a change,
/// which the cache would then keep for the new song (S464). Songs are "title|album" here.
struct ArtRead {
    /// Each read pulls about 1 MB over Apple events on the queue commands wait on; 4 s keeps that
    /// small while a cover Music fixes later still shows within a few seconds.
    static let reread: TimeInterval = 4
    private var asked: (title: String, album: String)?
    /// The songs asked about before, latest first; quick Nexts or a slow poll can skip some readings.
    private var recent: [(title: String, album: String)] = []
    private var prints: [String: Int] = [:]
    private var refusedAt: TimeInterval?

    /// A fingerprint of a cover's bytes, the same for the same picture within one run.
    static func fingerprint(_ data: Data) -> Int {
        var hasher = Hasher()
        data.withUnsafeBytes { hasher.combine(bytes: $0) }
        return hasher.finalize()
    }

    /// Returns whether the song is another than the one asked about last.
    @discardableResult
    mutating func ask(title: String, album: String) -> Bool {
        guard asked.map({ ($0.title, $0.album) != (title, album) }) ?? true else { return false }
        if let asked { recent = [asked] + recent.prefix(ArtAhead.count - 1) }
        asked = (title, album)
        refusedAt = nil
        return true
    }

    mutating func kept(print: Int, title: String, album: String) {
        if prints.count > ArtCache<Int>.limit { prints.removeAll() }
        prints["\(title)|\(album)"] = print
    }

    /// Whether `print` is the cover of the song asked about or a recent one, when that song is
    /// another than `song` and from another album, or either has none.
    func isStale(print: Int, for song: (title: String, album: String)) -> Bool {
        ((asked.map { [$0] } ?? []) + recent).contains {
            ($0.title, $0.album) != (song.title, song.album) && prints["\($0.title)|\($0.album)"] == print
                && ($0.album.isEmpty || $0.album != song.album)
        }
    }

    /// Whether the asked song's cover may be read from the player at `now`: after a refusal, once per `reread`.
    func mayRead(at now: TimeInterval) -> Bool {
        refusedAt.map { now - $0 >= Self.reread } ?? true
    }

    /// Whether the cover was refused before, so the next read is a re-read.
    var refused: Bool { refusedAt != nil }

    /// Whether a cover `read` from the player at `now` may be shown and kept for the song asked about:
    /// it must be read from that song and must not be a recent song's cover (`isStale`).
    mutating func accepts(read: (title: String, album: String), print: Int, at now: TimeInterval) -> Bool {
        guard let asked, (read.title, read.album) == (asked.title, asked.album) else { return false }
        if isStale(print: print, for: asked) {
            refusedAt = now
            return false
        }
        refusedAt = nil
        kept(print: print, title: asked.title, album: asked.album)
        return true
    }
}

/// Apple Music's next songs in its playlist, whose covers are read once per
/// song change so Next shows its cover at once (S462).
enum ArtAhead {
    static let count = 4

    /// With shuffle on or unknown, the playlist's order is not the playing order.
    static func reads(bundleID: String, shuffle: Bool?) -> Bool {
        bundleID == NowPlayingMonitor.music && shuffle == false
    }

    /// The 1-based playlist positions after `current`; only repeat all goes past the end.
    static func positions(after current: Int, of total: Int, repeatMode: NowPlayingMonitor.RepeatMode?) -> [Int] {
        guard current >= 1, current <= total else { return [] }
        let steps = min(count, repeatMode == .all ? total - 1 : total - current)
        return steps > 0 ? (1...steps).map { (current + $0 - 1) % total + 1 } : []
    }

    /// "title|album" of the player's songs already cached, which the read skips.
    static func cached<Image>(_ cache: ArtCache<Image>, bundleID: String) -> [String] {
        let prefix = bundleID + "|"
        return cache.keys.filter { $0.hasPrefix(prefix) }.map { String($0.dropFirst(prefix.count)) }
    }

    /// Stops before a store would start the cache over, which would drop the covers it warmed.
    static func warm<Image>(_ cache: inout ArtCache<Image>, bundleID: String,
                            songs: [(title: String, album: String, image: Image)]) {
        for song in songs where cache.count <= ArtCache<Image>.limit {
            cache.store(song.image, track: "\(bundleID)|\(song.title)|\(song.album)", address: nil)
        }
    }

    enum Step: Equatable { case next, stop, timedOut }

    /// After one read: a command waiting behind it or any error ends the song's read-ahead.
    static func step(code: Int?, commandsQueued: Int) -> Step {
        if code == -1712 { return .timedOut }
        return code == nil && commandsQueued == 0 ? .next : .stop
    }
}

/// A player can post its change notice before its own reading changes
/// (Spotify reads paused 329-395 ms after F8), so the notice starts a run of
/// quick readings until the play state shown before it changes, 2 s at most.
struct NoticeBurst {
    static let length: TimeInterval = 2
    private var before: Bool?
    private var since: TimeInterval = 0
    var running: Bool { before != nil }

    /// `shownPlaying`: the shown track's play state, nil while no card or
    /// panel shows one. True when a burst starts; a running one isn't stretched.
    mutating func notice(shownPlaying: Bool?, at now: TimeInterval) -> Bool {
        guard !running, let shownPlaying else { return false }
        before = shownPlaying
        since = now
        return true
    }

    /// True when this reading ends the burst.
    mutating func read(playing: Bool?, at now: TimeInterval) -> Bool {
        guard let before, playing != before || now - since >= Self.length else { return false }
        self.before = nil
        return true
    }
}

/// Whether Now Playing reads a player (S336). Until a player is known to be
/// allowed, it gets one Apple event that waits for the user's answer to macOS's
/// prompt, off `queue`, and while that is out a quiet one every `quietEvery`.
final class AutomationConsent {
    enum Verdict: Equatable { case allowed, denied, undecided }

    enum Step: Equatable {
        case read
        /// Denied: the player gives no reading.
        case refused
        /// Undecided, and the user hasn't read AudioSync's explanation yet.
        case hold
        case wait
    }

    /// How long the send waits for an answer: macOS takes its prompt down when the send times out.
    static let sendTimeout: TimeInterval = 300
    /// The same for a send that can't prompt, which holds back a prompting one for that player.
    static let quietTimeout: TimeInterval = 2
    /// Spotify 1.3.9 (2026-11-12) left the waiting send unanswered for 300 s while answering a quiet one at once.
    static let quietEvery: TimeInterval = 5

    /// `queue`: a player's verdict changed.
    var onVerdict: ((String, Verdict) -> Void)?
    /// The quiet repeat's clock and timer; a test replaces both so no real wait decides its result.
    var quietUptime: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    var quietLater: (DispatchQueue, TimeInterval, @escaping () -> Void) -> Void = { $0.asyncAfter(deadline: .now() + $1, execute: $2) }

    private let queue: DispatchQueue
    private let send: (String, Bool, @escaping (Int) -> Void) -> Void
    private var verdicts: [String: Verdict] = [:]
    private var sending: Set<String> = []
    private var prompting: Set<String> = []
    private var quietOut: Set<String> = []
    private var quietSent: [String: TimeInterval] = [:]

    /// `send(app, mayPrompt, done)` must not block `queue`; it reports 0 or the Apple Event Manager's error.
    init(queue: DispatchQueue, send: @escaping (String, Bool, @escaping (Int) -> Void) -> Void) {
        self.queue = queue
        self.send = send
    }

    /// `queue` only. A player not yet allowed gets the send, unless its last one is still out;
    /// it may prompt only once the user has read the explanation (`mayAsk`).
    func step(_ app: String, running: Bool, mayAsk: Bool) -> Step {
        guard running else { return .wait }
        let verdict = verdicts[app] ?? .undecided
        if verdict == .allowed { return .read }
        if !sending.contains(app) { start(app, mayPrompt: mayAsk) }
        if prompting.contains(app) { sendQuietly(app) }
        return verdict == .denied ? .refused : mayAsk ? .wait : .hold
    }

    /// Any reply but a refusal proves the event got through; these never reached the player.
    /// Spotify has no name property and replies -1728, which still counts as allowed.
    static func verdict(code: Int) -> Verdict {
        switch code {
        case NowPlayingMonitor.notPermitted: return .denied
        // Not running, gone, timed out, no interaction allowed, consent needed, or no event built.
        case -600, -609, -1712, -1713, -1744, -1: return .undecided
        default: return .allowed
        }
    }

    /// `queue` only. What a reading or command to an allowed `app` returned, 0 for success.
    func noted(_ app: String, code: Int) {
        switch code {
        case 0: set(app, .allowed, code: code, waited: nil)
        case NowPlayingMonitor.notPermitted: set(app, .denied, code: code, waited: nil)
        // errAETimeout: after a reset of the permission, a reading's 2 s timeout takes the new prompt down.
        case -1712: set(app, .undecided, code: code, waited: nil)
        default: break
        }
    }

    /// `queue` only.
    func mayCommand(_ app: String) -> Bool { verdicts[app] == .allowed }

    private func start(_ app: String, mayPrompt: Bool) {
        if verdicts[app] == nil { DebugTrace.log("Now Playing: sending \(app) one Apple event that waits for macOS's answer") }
        sending.insert(app)
        if mayPrompt { prompting.insert(app) }
        let sent = Date()
        send(app, mayPrompt) { [weak self] code in
            guard let self else { return }
            let waited = Date().timeIntervalSince(sent)
            self.queue.async {
                self.sending.remove(app)
                self.prompting.remove(app)
                let verdict = Self.verdict(code: code)
                // A quiet send may have found the player allowed while this one hung.
                if verdict == .undecided && self.verdicts[app] == .allowed { return }
                self.set(app, verdict, code: code, waited: waited)
            }
        }
    }

    /// Only an allowed answer counts: -1744 means macOS still waits on the user, and a refusal is the waiting send's to report.
    private func sendQuietly(_ app: String) {
        // Uptime, as `asyncAfter` counts it, so the repeat below never finds itself early.
        let sent = quietUptime()
        guard !quietOut.contains(app), quietSent[app].map({ sent - $0 >= Self.quietEvery }) ?? true else { return }
        quietOut.insert(app)
        quietSent[app] = sent
        send(app, false) { [weak self] code in
            guard let self else { return }
            let waited = self.quietUptime() - sent
            self.queue.async {
                self.quietOut.remove(app)
                DebugTrace.log(String(format: "Now Playing: the quiet send to %@ returned Apple event code %ld after %.1f s",
                                      app, code, waited))
                if Self.verdict(code: code) == .allowed {
                    self.set(app, .allowed, code: code, waited: waited, quiet: true)
                    return
                }
                // Readings stop while nothing shows or sends Now Playing, so the repeat can't wait for one.
                self.quietLater(self.queue, Self.quietEvery) { [weak self] in
                    guard let self, self.prompting.contains(app) else { return }
                    self.sendQuietly(app)
                }
            }
        }
    }

    /// `waited`: how long the waiting send, or the quiet one, took; nil for a reading or command.
    static func changeLine(app: String, from old: Verdict?, to new: Verdict, code: Int, waited: TimeInterval?,
                           quiet: Bool = false) -> String {
        let cause = waited.map { String(format: "the %@ send after %.1f s", quiet ? "quiet" : "waiting", $0) } ?? "a reading or command"
        return "Now Playing: \(app) went from \(old.map { "\($0)" } ?? "unknown") to \(new) on Apple event code \(code) from \(cause)"
    }

    private func set(_ app: String, _ verdict: Verdict, code: Int, waited: TimeInterval?, quiet: Bool = false) {
        let old = verdicts.updateValue(verdict, forKey: app)
        guard old != verdict else { return }
        DebugTrace.log(Self.changeLine(app: app, from: old, to: verdict, code: code, waited: waited, quiet: quiet))
        onVerdict?(app, verdict)
    }
}

/// When the AirPlay speakers take an explicit pause (P213): a play-pause the
/// user sent to the player, from a speaker's remote or the window's button,
/// with the player read as playing, or the player itself seen going from
/// playing to paused. Play-pause reaches the player as a toggle, so its
/// direction comes from the reading; without one the speakers keep playing.
/// Nothing here looks at the audio: silence never pauses.
struct ExplicitPause {
    enum Step { case nothing, pause, resume }

    /// How long after a pause a reading may still predate the player's own
    /// pause. Longer than the receivers' buffer, so a later resume never
    /// undoes the flush audibly.
    static let staleReading: TimeInterval = 3

    /// How much sound the capture carries, in total, before a paused stream
    /// resumes on its own.
    static let soundToResume: Double = 0.2

    /// The player the pause was taken for, and when.
    private var pausedApp: String?
    private var pausedAt: Date?
    /// The capture's sound total when `staleReading` had passed since the pause.
    private var heardFrom: Double?
    /// The previous reading, so only a change the readings show counts.
    private var last: (app: String, playing: Bool)?

    var isPaused: Bool { pausedAt != nil }

    /// A player's scripted `state` as the pause reads it: playing, paused,
    /// or nil for any other, so seeking or a stop is never taken for a pause.
    static func playerState(_ state: String) -> Bool? {
        switch state {
        case "playing": return true
        case "paused": return false
        default: return nil
        }
    }

    /// A play-pause goes to `app`, read as playing, paused or (nil) not at
    /// all. A paused stream resumes whatever the reading says, so a toggle
    /// never leaves the speakers silent.
    mutating func toggled(app: String?, playing: Bool?, at now: Date) -> Step {
        if isPaused { return clear() }
        guard let app, playing == true else { return .nothing }
        pausedApp = app
        pausedAt = now
        heardFrom = nil
        return .pause
    }

    /// The capture carried `sound` seconds of sound so far, a running total.
    /// A paused stream resumes once `soundToResume` of it came after
    /// `staleReading` past the pause: another app plays, whatever the reading
    /// says. Sound before that may be the paused player's last audio.
    mutating func heard(sound: Double, at now: Date) -> Step {
        guard let pausedAt = pausedAt, now.timeIntervalSince(pausedAt) >= Self.staleReading else { return .nothing }
        let from = heardFrom ?? sound
        heardFrom = from
        return sound - from >= Self.soundToResume ? clear() : .nothing
    }

    /// A reading that started at `readAt`. The player seen going from playing
    /// to paused pauses a stream the speakers play (`sending`); seen going
    /// from paused to playing, it resumes one at once. A paused stream also
    /// resumes once a reading started `staleReading` after the pause shows
    /// anything but the same player paused: it plays, another player counts,
    /// or none does.
    mutating func read(app: String?, playing: Bool?, at readAt: Date, sending: Bool) -> Step {
        let previous = last
        if let app, let playing { last = (app, playing) } else { last = nil }
        var turned: Bool?
        if let previous, let app, let playing, previous.app == app, previous.playing != playing { turned = playing }
        if !isPaused {
            guard turned == false, sending, let app else { return .nothing }
            pausedApp = app
            pausedAt = readAt
            heardFrom = nil
            return .pause
        }
        if turned == true { return clear() }
        guard let pausedAt = pausedAt, readAt.timeIntervalSince(pausedAt) >= Self.staleReading else { return .nothing }
        if let app, app == pausedApp, playing == false { return .nothing }
        return clear()
    }

    /// The readings stopped: the next one starts afresh, and a paused stream
    /// resumes.
    mutating func readingsStopped() -> Step {
        last = nil
        return clear()
    }

    /// The capture restarted or a play-pause came while paused: a paused
    /// stream resumes.
    mutating func clear() -> Step {
        guard isPaused else { return .nothing }
        pausedApp = nil
        pausedAt = nil
        heardFrom = nil
        return .resume
    }
}

/// Resume Playback After Sleep (S465): what the sleep notes, and whether the
/// wake sends that player play.
enum WakeResume {
    /// The player and song playing when the Mac went to sleep.
    struct Noted: Equatable {
        let bundleID: String
        let title: String
        let artist: String
        let album: String
    }

    enum Verdict: Equatable {
        case resume
        case wait
        case skip(String)
    }

    /// A noted player from the sleep until the wake's verdict.
    struct Pending {
        let noted: Noted
        /// System uptimes, so a clock change during the sleep moves neither.
        var wokeAt: TimeInterval?
        var backAt: TimeInterval?
        var readAfterBack = false
        var userActed = false
        /// The AirPlay speakers that played at the sleep, until seen not playing.
        var stale: Set<String> = []
        var streamingSince: TimeInterval?

        /// Whether an AirPlay speaker plays after the sleep: one that played at the sleep counts once
        /// it plays again after a tick saw it not playing, or once it `survived` the sleep.
        mutating func airplayBack(playing: Set<String>, survived: Bool) -> Bool {
            if survived { stale = [] }
            stale.formIntersection(playing)
            return !playing.subtracting(stale).isEmpty
        }
    }

    // The sender's 2 s feedback interval plus its 10 s response timeout: a session the sleep broke has dropped by then.
    static let survivedAfter: TimeInterval = 12

    // A wake's Wi-Fi rejoin and AirPlay reconnect take seconds; past 30 s a play would surprise rather than resume.
    static let giveUpAfter: TimeInterval = 30

    static func noted(enabled: Bool, streaming: Bool, reading: NowPlayingMonitor.Track?) -> Noted? {
        guard enabled, streaming, let reading, reading.isPlaying,
              NowPlayingMonitor.supported.contains(reading.bundleID) else { return nil }
        return Noted(bundleID: reading.bundleID, title: reading.title, artist: reading.artist, album: reading.album)
    }

    /// `after`: a reading taken once the outputs were back, nil until one came.
    static func decide(enabled: Bool, noted: Noted?, streaming: Bool, userActed: Bool, playerRuns: Bool,
                       outputsBack: Bool, after: NowPlayingMonitor.Track?, waited: TimeInterval) -> Verdict {
        guard enabled else { return .skip("the switch is off") }
        guard let noted else { return .skip("nothing was noted at sleep") }
        guard !userActed else { return .skip("the user acted or the player played since the wake") }
        guard streaming else { return .skip("streaming is off") }
        guard playerRuns else { return .skip("the player quit") }
        guard outputsBack, let after else {
            return waited < giveUpAfter ? .wait : .skip("the outputs or a reading did not come within 30 s")
        }
        guard after.bundleID == noted.bundleID else { return .skip("another player is read") }
        guard after.title == noted.title, after.artist == noted.artist, after.album == noted.album else {
            return .skip("another song is read")
        }
        guard !after.isPlaying else { return .skip("the player already plays") }
        return .resume
    }
}
