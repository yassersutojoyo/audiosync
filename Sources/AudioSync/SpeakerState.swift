import CoreAudio
import Foundation

/// How a speaker row shows a speaker, and what a click on it does.
///
/// Turning streaming off keeps the speakers that were on, so the next start
/// plays to them again. While streaming is off those speakers are shown as
/// waiting, not as playing, and a click on any speaker turns it on and starts
/// streaming (to it and to the others waiting) instead of switching it off.
enum SpeakerState: Equatable {
    /// Not chosen.
    case off
    /// Chosen while streaming is off: plays once streaming starts.
    case willPlay
    /// Chosen while streaming: playing.
    case playing

    init(enabled: Bool, streaming: Bool) {
        if !enabled { self = .off } else { self = streaming ? .playing : .willPlay }
    }

    /// True when a click asks to turn the speaker on (which also starts
    /// streaming when it is off); false when it asks to turn it off.
    var clickTurnsOn: Bool { self != .playing }

    /// How the badge shows a speaker in `state`: one another device took is
    /// on but not playing ours (S482).
    static func look(_ state: SpeakerState, taken: Bool) -> SpeakerState {
        state == .playing && taken ? .willPlay : state
    }
}

/// Whether an AirPlay speaker can be played to as it is, from what discovery
/// reports. Shown next to the speaker so a code request isn't a surprise.
enum SpeakerAvailability: Equatable {
    /// Plays without asking for anything (local speakers are always open).
    case open
    /// Asks for a PIN or password, which AudioSync asks for when it's turned on.
    case needsCode
    /// Asks for a code every time it connects, so auto-connect leaves it off.
    case codeEveryTime
    /// A stereo pair or home theater group none of whose members can play (P176).
    case cantPlay(NativeReceiver.Availability)

    init(_ access: AirPlayPairing.Access) {
        switch access {
        case .open: self = .open
        case .code: self = .needsCode
        }
    }

    /// A row's availability: one that asks for a code every time says so
    /// while it asks for one or is off (paired for this run, it is open).
    init(_ access: AirPlayPairing.Access, everyTime: Bool, on: Bool) {
        let shown = SpeakerAvailability(access)
        self = everyTime && (shown == .needsCode || !on) ? .codeEveryTime : shown
    }
}

/// When streaming starts and stops by itself, from the speakers the user chose.
enum StreamingPolicy {
    /// Turning a speaker on while nothing streams starts streaming to it (and
    /// to every other speaker that is on).
    static func startsStreaming(turnedOn: Bool, streaming: Bool) -> Bool {
        turnedOn && !streaming
    }

    /// At least one speaker is on, so there is something to stream to.
    static func hasSpeaker(enabledAirPlay: Set<String>, enabledLocal: Set<String>) -> Bool {
        !enabledAirPlay.isEmpty || !enabledLocal.isEmpty
    }

    /// A start the user asked for (the power switch, a phone, a preset)
    /// streams with every speaker off, and the first speaker turned on
    /// joins. AudioSync on its own still waits for a speaker.
    static func startsWithoutSpeaker(origin: StartOrigin) -> Bool { origin != .automatic }

    /// Whether auto-connect starts streaming once its speakers are switched on:
    /// only with one on, so a refused speaker posts no start notice (S162, S383).
    static func autoConnectStarts(hasSpeaker: Bool, streaming: Bool, userStopped: Bool, autoStartFailed: Bool) -> Bool {
        hasSpeaker && !streaming && !userStopped && !autoStartFailed
    }

    /// Whether a start goes ahead. `continuing`: a rebuild or a source switch
    /// of the session; `hadSpeaker`: a speaker was on in that session. Only a
    /// session that began with every speaker off carries on without one: once
    /// the last speaker went off, an automatic retry would capture, and mute,
    /// the whole Mac for nobody.
    static func starts(hasSpeaker: Bool, continuing: Bool, hadSpeaker: Bool, origin: StartOrigin) -> Bool {
        hasSpeaker || (continuing && !hadSpeaker) || startsWithoutSpeaker(origin: origin)
    }

    /// Streaming with every speaker switched off: nothing to stream to, so it
    /// stops. A speaker that is on but unplugged or out of reach still counts.
    /// `hadSpeaker`: a speaker was on at some point in this session; one
    /// started with every speaker off waits for the first.
    static func isIdle(streaming: Bool, hadSpeaker: Bool = true,
                       enabledAirPlay: Set<String>, enabledLocal: Set<String>) -> Bool {
        streaming && hadSpeaker && !hasSpeaker(enabledAirPlay: enabledAirPlay, enabledLocal: enabledLocal)
    }

    /// Whether a session started with every speaker off now counts as having
    /// had one (`isIdle`'s `hadSpeaker`): `switchedOn`, a speaker is on;
    /// `playing`, one of them plays. One switched on that fails before it
    /// plays, such as an AirPlay speaker asking for a code every time,
    /// doesn't count.
    static func countsForSession(switchedOn: Bool, playing: Bool) -> Bool { switchedOn && playing }

    /// The speaker list's "No speaker is on" line.
    static func showsNoSpeakerOn(streaming: Bool, enabledAirPlay: Set<String>, enabledLocal: Set<String>) -> Bool {
        streaming && !hasSpeaker(enabledAirPlay: enabledAirPlay, enabledLocal: enabledLocal)
    }

    /// The "No speaker is on" line above the speaker rows of the menu bar
    /// panel or the main window, shown only when there is a row to turn on.
    static func showsNoSpeakerOnLine(noSpeakerOn: Bool, rows: Int) -> Bool {
        noSpeakerOn && rows > 0
    }

    /// The speakers the panel counts as on. AirPlay rows are hidden while the
    /// sender has failed (`AppModel.shownAirPlay`), so those don't count.
    static func activeSpeakers(airPlay: [Bool], senderFailed: Bool, others: [Bool]) -> Int {
        ((senderFailed ? [] : airPlay) + others).filter { $0 }.count
    }
}

/// Whether the Mac's own output is silent while streaming: only while a
/// speaker that is on can play (S162). Playing on its own, it goes silent once
/// a speaker is heard; silent, it comes back once every speaker that is on has
/// been off the device list for as long as a brief loss lasts (S328). Times
/// are the host's uptime in seconds.
struct OwnOutput {
    private(set) var silent = true
    /// When `silent` turns over, unless what asks for it ends first.
    private(set) var dueAt: Double?

    /// A new session, not a rebuild or a source switch of the running one.
    mutating func started(hasSpeaker: Bool) {
        silent = hasSpeaker
        dueAt = nil
    }

    /// `present`: a network speaker is on, or a local one whose device is
    /// listed. `heardAfterS`: how long after it starts the first of the
    /// playing speakers is heard; nil while none plays.
    mutating func update(present: Bool, heardAfterS: Double?, now: Double) {
        let returns: Double? = present || heardAfterS != nil ? nil : LocalBriefLoss.holdSeconds
        guard let wait = silent ? returns : heardAfterS else {
            dueAt = nil
            return
        }
        let due = min(dueAt ?? .infinity, now + wait)
        dueAt = due
        guard now >= due else { return }
        silent.toggle()
        dueAt = nil
    }
}

/// Which local speakers the running engine attaches and detaches so its
/// renderers match the speakers that are on. A speaker that is on but whose
/// device is missing (unplugged, Bluetooth out of range) stays on and is
/// attached as soon as its device is listed again.
enum LocalOutputSync {
    struct Plan: Equatable {
        /// On, listed, and not playing yet: start a renderer (sorted by UID).
        var attach: [String]
        /// Playing but switched off: stop its renderer (sorted by UID).
        var detach: [String]
        /// On and playing, but bound to a device ID other than the one its
        /// UID is listed with now: the device came back under a new ID
        /// without an "is alive" notice (EC1). Stop its renderer first; it is
        /// in `attach` too, so it starts again on the listed device (sorted).
        var restart: [String] = []
    }

    /// - Parameters:
    ///   - enabled: the local speakers (device UIDs) that are on.
    ///   - active: the UIDs with a running renderer.
    ///   - available: the UIDs of the output devices present right now.
    ///   - bound: the device ID each running renderer was started on.
    ///   - listed: the device ID each available UID has right now.
    ///
    /// A running speaker that is on is restarted only when both IDs are
    /// known and differ. One whose UID isn't listed is left alone: there is
    /// nothing to start it on, and a list read during a glitch must not stop
    /// a speaker that plays.
    static func plan(enabled: Set<String>, active: [String], available: Set<String>,
                     bound: [String: AudioObjectID] = [:], listed: [String: AudioObjectID] = [:]) -> Plan {
        let running = Set(active)
        let restart = running.filter { uid in
            guard enabled.contains(uid), available.contains(uid),
                  let was = bound[uid], let now = listed[uid] else { return false }
            return was != now
        }
        return Plan(attach: enabled.filter { (!running.contains($0) || restart.contains($0)) && available.contains($0) }
                        .sorted(),
                    detach: running.filter { !enabled.contains($0) }.sorted(),
                    restart: restart.sorted())
    }
}

/// The calls the local-output sync makes on the running engine. `StreamEngine`
/// conforms; the logic tests drive the sync with a double whose attach throws.
protocol LocalOutputEngine: AnyObject {
    /// The UIDs with a running renderer.
    var activeOutputUIDs: [String] { get }
    /// Starts a renderer for `uid` on `device`; throws when it won't start.
    func attachOutput(uid: String, device: AudioObjectID, delayMs: Double, gain: Double) throws
    /// Stops the renderer of `uid`.
    func detachOutput(uid: String)
    /// Stops the renderers of `uids` together, so they fade out at once and
    /// cost one wait (S186).
    func detachOutputs(uids: [String])
    /// As `detachOutputs(uids:)`; with `keepingLeads`, each output's start
    /// lead keeps counting in the session lead while it restarts (S328).
    func detachOutputs(uids: [String], keepingLeads: Bool)
    /// Sets the linear gain of the renderer of `uid`.
    func setGain(uid: String, g: Double)
}

extension LocalOutputEngine {
    /// One `detachOutput` per UID, for an engine without fades.
    func detachOutputs(uids: [String]) {
        for uid in uids { detachOutput(uid: uid) }
    }
}

extension LocalOutputSync {
    /// A local speaker whose renderer wouldn't start.
    struct Failure: Equatable {
        var uid: String
        /// The name macOS shows for its device.
        var deviceName: String
        /// The session's capture rate (Hz) when the core refused it as too
        /// high for the ring; nil for any other failure.
        var refusedCaptureRate: Double? = nil
        /// What the device said when it refused the start while still listed
        /// (S331), for the debug log; nil for a hard failure (S69).
        var refusal: String? = nil
        /// Another process holds the device in hog mode (S331).
        var busy = false
    }

    /// What one sync did to the engine.
    struct Applied: Equatable {
        /// The speakers attached, each with the hold-back (ms) it started at.
        var attached: [String: Double] = [:]
        /// The speakers detached (sorted by UID).
        var detached: [String] = []
        /// The speakers whose renderer wouldn't start, in attach order.
        var failures: [Failure] = []
        /// The speakers stopped to start again on their device's new ID
        /// (sorted by UID); each one is in `attached` or `failures` too.
        var restarted: [String] = []
        /// The device ID each attached speaker was started on, for the next
        /// sync's `bound`.
        var devices: [String: AudioObjectID] = [:]
    }

    /// Attaches and detaches on `engine` what `plan` asks for, given the
    /// devices listed now (a UID listed twice: the first device counts) and
    /// the device ID each running renderer was started on (`bound`). Each
    /// attach starts at its target hold-back (0 without one) and its gain; one
    /// that throws is logged and comes back as a failure.
    static func apply(enabled: Set<String>, listing: [AudioDevices.Device], to engine: LocalOutputEngine,
                      bound: [String: AudioObjectID] = [:], relinked: (String) -> Void = { _ in },
                      holdBacks: [String: Double], gain: (String) -> Double) -> Applied {
        var deviceByUID: [String: AudioDevices.Device] = [:]
        for device in listing where deviceByUID[device.uid] == nil {
            deviceByUID[device.uid] = device
        }
        let steps = plan(enabled: enabled, active: engine.activeOutputUIDs, available: Set(deviceByUID.keys),
                         bound: bound, listed: deviceByUID.mapValues(\.id))
        var applied = Applied()
        if !steps.restart.isEmpty {   // off the dead device ID first, so the attach below starts them again (EC1)
            DebugTrace.log("[AudioSync] local output(s) on a new device ID, restarting: "
                + steps.restart.joined(separator: ", "))
            engine.detachOutputs(uids: steps.restart, keepingLeads: true)
            steps.restart.forEach(relinked)
            applied.restarted = steps.restart
        }
        for uid in steps.attach {
            guard let device = deviceByUID[uid] else { continue }   // not listed yet: a later call attaches it
            let holdBack = holdBacks[uid] ?? 0
            do {
                try engine.attachOutput(uid: uid, device: device.id, delayMs: holdBack, gain: gain(uid))
                applied.attached[uid] = holdBack
                applied.devices[uid] = device.id
            } catch let startError {
                var failure = Failure(uid: uid, deviceName: device.name)
                let known = startError as? OutputRenderer.StartFailure
                if case .captureRateTooHigh(let rate)? = known {
                    failure.refusedCaptureRate = rate
                }
                if known?.isRefusal == true {
                    failure.refusal = String(describing: startError)   // the host logs it once, not every 3 s
                    failure.busy = known?.isBusy == true
                } else {
                    DebugTrace.log("[AudioSync] local output \(uid) failed to start: \(startError)")
                }
                applied.failures.append(failure)
            }
        }
        engine.detachOutputs(uids: steps.detach)   // together, so they fade out at once (S186)
        applied.detached = steps.detach
        return applied
    }

    /// The refused capture rate for one alert naming all of `failures`: only
    /// when every one of them failed for it, else nil (the generic text).
    static func sharedRefusedRate(_ failures: [Failure]) -> Double? {
        let rates = failures.compactMap(\.refusedCaptureRate)
        return !rates.isEmpty && rates.count == failures.count ? rates.first : nil
    }

    /// What the app does about the speakers that wouldn't start (S69).
    struct FailureReport: Equatable {
        /// The local speakers left on. Each failed one is switched off, so it
        /// no longer holds the others back and the next reconcile doesn't try it again.
        var enabled: Set<String>
        /// The device names for one alert, only when the user made the change.
        var alertNames: [String]?
        /// One notice per failed speaker, so each one clears by itself.
        var notices: [Failure]
    }

    /// nil when no attach failed hard: nothing to report, since a refused one
    /// stays on and is tried again (S331). Otherwise the app applies the
    /// report, then stops streaming if no speaker is left on
    /// (`StreamingPolicy.isIdle`): the failed one may have been the only one.
    static func report(_ failures: [Failure], enabled: Set<String>, origin: StartOrigin) -> FailureReport? {
        let hard = failures.filter { $0.refusal == nil }
        guard !hard.isEmpty else { return nil }
        return FailureReport(enabled: enabled.subtracting(hard.map(\.uid)),
                             alertNames: origin == .user ? hard.map(\.deviceName) : nil,
                             notices: hard)
    }

    /// A master change (S72): every running renderer gets its gain again, as
    /// `gain` works it out from the speaker's own volume and the new master (S71).
    static func reapplyGains(on engine: LocalOutputEngine, gain: (String) -> Double) {
        for uid in engine.activeOutputUIDs { engine.setGain(uid: uid, g: gain(uid)) }
    }
}

/// A Bluetooth speaker's first stream on a link that has just come up can
/// play later than its reported latency for the whole stream, while the same
/// output started again a moment later plays in time (S325). This watch tells
/// which starts are the first on such a link and restarts each of those once.
/// Main thread only.
final class FreshLinkWatch {
    /// How long after its fresh-link start an output restarts.
    static let restartAfterS = 2.0
    /// The rest between the old output's fade and the new start; the sitting's
    /// switch-off and on that played in time had 1.4 s between them.
    static let rejoinPauseS = 1.0

    enum Decision: Equatable {
        case notBluetooth
        /// The device was listed at launch or its appearance was used up by a restart.
        case settled
        case restart(linkAgeS: Double)
    }

    private var listed: Set<String>?
    private var appearedAt: [String: Double] = [:]
    private var pending: [String: (ticket: Int, session: Int)] = [:]
    private var leftIn: [String: Int] = [:]
    /// Outputs whose next start in that session re-seats the others: the first
    /// after a return mid-session.
    private var reseat: [String: Int] = [:]
    /// The uptime of each output's latest re-seat; the next waits `reseatEveryS`.
    private var reseatedAt: [String: Double] = [:]
    static let reseatEveryS = 300.0
    private var nextTicket = 0
    /// Outputs between their restart's fade-out and their new start: the
    /// sync leaves them off.
    private(set) var held: Set<String> = []

    /// A device list read at `now` (seconds on a monotonic clock) while
    /// `session` plays (nil when stopped).
    func noteListing(_ uids: [String], now: Double, session: Int? = nil) {
        let current = Set(uids)
        if let before = listed {
            for uid in before.subtracting(current) {
                reseat[uid] = nil
                leftIn[uid] = session
            }
            for uid in current.subtracting(before) {
                appearedAt[uid] = now
                let left = leftIn.removeValue(forKey: uid)
                guard let session, left == session else { continue }
                reseat[uid] = session
            }
        }
        appearedAt = appearedAt.filter { current.contains($0.key) }
        listed = current
    }

    /// Output `uid`'s link dropped and came back while its UID stayed listed:
    /// a stall, a restart on a new device ID or a loss inside one rescan.
    func relinked(uid: String, now: Double) { appearedAt[uid] = now }

    /// What to do with output `uid` that has just started at `now` in
    /// `session`. A restart uses up the appearance and arms a ticket
    /// (`pendingTicket`) that only that session can use.
    func decide(uid: String, bluetooth: Bool, now: Double, session: Int) -> Decision {
        guard bluetooth else { return .notBluetooth }
        // No window: a start refused every 3 s (S331) can play first long after the link came up.
        guard let appeared = appearedAt.removeValue(forKey: uid) else { return .settled }
        nextTicket += 1
        pending[uid] = (nextTicket, session)
        return .restart(linkAgeS: now - appeared)
    }

    func pendingTicket(uid: String) -> Int? { pending[uid]?.ticket }

    /// The restart's time came in `session`: true when `ticket` is still the
    /// armed one and its session still runs, and then `uid` is held off the
    /// sync until `release`. A ticket from an ended session is dropped: the
    /// new session started the output again already.
    func begin(uid: String, ticket: Int, session: Int) -> Bool {
        guard let armed = pending[uid], armed.ticket == ticket else { return false }
        pending[uid] = nil
        guard armed.session == session else { return false }
        held.insert(uid)
        return true
    }

    func release(uid: String) { held.remove(uid) }

    /// Whether output `uid`, just started in `session` at `now`, re-seats the
    /// other outputs; true once per arming, and at most once per `reseatEveryS`.
    func takeReseat(uid: String, session: Int, now: Double) -> Bool {
        guard reseat.removeValue(forKey: uid) == session else { return false }
        if let last = reseatedAt[uid], now - last < Self.reseatEveryS { return false }
        reseatedAt[uid] = now
        return true
    }

    /// The re-seat armed for `uid` goes: its restart's new start failed.
    func dropReseat(uid: String) { reseat[uid] = nil }

    /// The forced `setDelay` calls that re-seat every running output but
    /// `uid`, each at its current hold-back; one whose hold-back moved from
    /// `before` was re-timed by the same sync and already faded once.
    static func reseats(of uid: String, running: [String], holdBacks: [String: Double],
                        before: [String: Double]) -> [String: Double] {
        holdBacks.filter { $0.key != uid && running.contains($0.key) && before[$0.key] == $0.value }
    }

    /// The output stopped another way (switched off, lost): no restart.
    func cancel(uid: String) {
        pending[uid] = nil
        reseat[uid] = nil
    }

    /// The Mac goes to sleep: the restarts still due are dropped, since the link's
    /// timing before the sleep says nothing about it after. Returns the UIDs whose 2 s restart went.
    @discardableResult
    func sleeping() -> [String] {
        let dropped = Array(pending.keys)
        pending = [:]
        reseat = [:]
        return dropped
    }
}
