import CAudioSyncCore
import Foundation

// Google Cast speakers, through the core's Cast sender (`asc_cast_*`): what
// discovery lists, the one device the user turned on, its session's attempt
// and status, its volume and its offset. Pure state, so the logic suite
// drives it; `CastSender` talks to the core and `AppDelegate+Cast` wires the
// two together.
//
// One device plays at a time (CAST_SPEC C2); a Cast group is one of them,
// with one volume and one offset under its own ID (C89 to C102). Cast has
// no shared clock, so a device is kept in step only by the offset the user
// sets by ear (C74 to C77): while one is on, local outputs wait that long
// for it. Every event of a session carries the
// attempt number `asc_cast_start` returned; one of an attempt that is no
// longer current is dropped, so a late end never turns off a speaker the
// user turned on again.

/// A Cast device's ID as the app's rows and notices use it ("cast:<device
/// ID>"), and its speaker key ("cc:<device ID>", S243) that names, groups and
/// presets keep.
enum CastID {
    static let prefix = "cast:"

    static func app(_ device: String) -> String { prefix + device }

    /// The Cast speaker that is on, as the streaming policy counts it with the AirPlay ones (S162).
    static func switchedOn(_ enabled: String?) -> Set<String> { enabled.map { [app($0)] } ?? [] }

    static func device(_ appID: String) -> String? {
        appID.hasPrefix(prefix) ? String(appID.dropFirst(prefix.count)) : nil
    }

    static func key(_ device: String) -> String { SpeakerKey.make(id: device, kind: .cast) }

    /// The device ID of a Cast speaker's key; nil for any other key.
    static func device(key: String) -> String? {
        guard let (id, kind) = SpeakerKey.parseAny(key), kind == .cast else { return nil }
        return id
    }

    /// A row's app ID as its key; one without the "cast:" prefix is taken as the device ID itself.
    static func key(appID: String) -> String { key(device(appID) ?? appID) }

    /// A Cast key as the row's app ID; nil for any other key.
    static func app(key: String) -> String? { device(key: key).map { app($0) } }
}

struct CastDevice: Equatable {
    let id: String
    var name: String
    var model: String
    /// A Cast group, played as one speaker.
    var group: Bool
    /// Its records went away while a session with it runs.
    var offline: Bool
    /// Added by address; no browse has found its `id` yet (C18).
    var manual: Bool
    /// Its kind from its record (C138).
    var product: ProductKind

    init(id: String, name: String, model: String = "", group: Bool = false, offline: Bool = false,
         manual: Bool = false, product: ProductKind = .unknown) {
        self.id = id
        self.name = name
        self.model = model
        self.group = group
        self.offline = offline
        self.manual = manual
        self.product = product
    }
}

enum CastDeviceChange: Equatable {
    /// `offsetMs`: what the device memory holds for it, nil when nothing.
    /// `former`: the `manual:` ID it was listed under until a browse found
    /// it (C18), nil otherwise. `offsetMoved`: that re-key moved the
    /// address's offset to the ID.
    case appeared(CastDevice, offsetMs: Double?, former: String? = nil, offsetMoved: Bool = false)
    case changed(CastDevice, offsetMs: Double?)
    case gone(id: String)

    var id: String {
        switch self {
        case .appeared(let device, _, _, _), .changed(let device, _): return device.id
        case .gone(let id): return id
        }
    }
}

/// One member of the playing group, as its session reports it (C94, C95).
struct CastMember: Equatable {
    /// Its device ID, whether or not a browse has listed it, or "".
    var id: String
    /// The name the group gives it, or "".
    var name: String
}

/// What a Cast group's row says about its members.
enum CastGroupMembers: Equatable {
    /// Off, or its session hasn't played yet.
    case notReported
    /// It plays and reported no member list (C94).
    case unknown
    case known([String])
}

/// Where the session of the device that is on stands.
enum CastStatus: Equatable {
    case idle, connecting, playing, reconnecting, paused
}

/// Why a Cast speaker went off, or stayed off, for its notice.
enum CastProblem: Equatable {
    /// Another Cast speaker is on: one at a time.
    case busy
    case notResponding
    case refused
    /// The device never fetched the stream: most likely a firewall.
    case blocked
    case takenOver
    case connectionLost
    /// It left the list when AudioSync's own search stopped, with no session to keep it.
    case searchStopped
    /// Its answer to device authentication failed the checks: off, not retried (C130).
    case notGenuine
    /// It didn't prove it's genuine and plays anyway; it stays on (C131).
    case unauthenticated
}

enum CastError: Equatable {
    case connect, launch, media, noFetch, stream, noSession, volumeFixed, volume, artwork, `internal`, noAddress
    case notGenuine
    /// The device's TLS certificate is outside its dates by this Mac's clock (C124).
    case clock
    /// This Mac's own network is down, unrouted or without its address (C80).
    case ownNetwork
    case other(Int32)

    init?(_ code: Int32) {
        switch code {
        case 0: return nil
        case ASC_CAST_ERROR_CONNECT: self = .connect
        case ASC_CAST_ERROR_LAUNCH: self = .launch
        case ASC_CAST_ERROR_MEDIA: self = .media
        case ASC_CAST_ERROR_NO_FETCH: self = .noFetch
        case ASC_CAST_ERROR_STREAM: self = .stream
        case ASC_CAST_ERROR_NO_SESSION: self = .noSession
        case ASC_CAST_ERROR_VOLUME_FIXED: self = .volumeFixed
        case ASC_CAST_ERROR_VOLUME: self = .volume
        case ASC_CAST_ERROR_ARTWORK: self = .artwork
        case ASC_CAST_ERROR_INTERNAL: self = .internal
        case ASC_CAST_ERROR_NO_ADDRESS: self = .noAddress
        case ASC_CAST_ERROR_REFUSED: self = .notGenuine
        case ASC_CAST_ERROR_CLOCK: self = .clock
        case ASC_CAST_ERROR_OWN_NETWORK: self = .ownNetwork
        default: self = .other(code)
        }
    }
}

/// How an attempt ended.
enum CastEnd: Equatable {
    /// AudioSync's own stop.
    case stopped
    /// Somebody stopped the app or the stream, and the device says nothing of another use (C43).
    case takenOver
    /// Stopped before it started.
    case deselected
    /// Its channel died while nothing played and its app was gone: not
    /// relaunched, it waits for sound (C141).
    case quiet
    /// A start nobody asked for found it in use or in standby and left it
    /// alone, or somebody took it over: it waits for sound (C43, C152).
    /// `detail` as in `failed`.
    case leftAlone(standby: Bool, detail: String = "")
    /// `detail` is the core's text for the debug log.
    case failed(CastError?, detail: String = "")

    /// What the user is told; nil for a stop the user or AudioSync asked for.
    var problem: CastProblem? {
        switch self {
        case .stopped, .deselected, .quiet, .leftAlone: return nil
        case .takenOver: return .takenOver
        case .failed(.connect, _): return .notResponding
        case .failed(.launch, _), .failed(.media, _): return .refused
        case .failed(.noFetch, _): return .blocked
        case .failed(.stream, _), .failed(.internal, _): return .connectionLost
        case .failed(.notGenuine, _): return .notGenuine
        case .failed: return .notResponding
        }
    }
}

struct CastVolume: Equatable {
    /// 0 to 1.
    var level: Double
    var muted: Bool
    /// The device's volume can't be changed from here.
    var fixed: Bool
    /// The device's own volume step, 0 to 1; 0 while it reports none (C69).
    var step = 0.0
}

/// How the arrow keys move a Cast device's volume.
enum CastVolumeStep: Equatable {
    /// One of the device's own steps, sent as a step (C69).
    case device(up: Bool)
    /// This level, 0 to 1, sent as it is: the device reports no step.
    case level(Double)
}

/// What the sender reported, copied out of the core's event.
enum CastEvent: Equatable {
    /// The device plays the stream in `format`, an `ASC_CAST_FORMAT_` code.
    case started(attempt: UInt64, format: Int32)
    case playing(attempt: UInt64)
    /// Someone paused the device itself; a playing event follows its next play (C113).
    case paused(attempt: UInt64)
    /// `detail` here, in `recovering` and in `formatFallback` is the core's text for the debug log (C20).
    case connectFailed(attempt: UInt64, error: CastError?, retryMs: Int64, detail: String = "")
    case recovering(attempt: UInt64, detail: String = "")
    case recovered(attempt: UInt64)
    case reloaded(attempt: UInt64)
    /// `answersMute`: the first status since a mute was sent (C70).
    case volume(attempt: UInt64, CastVolume, answersMute: Bool = false)
    /// A level asked for that no status will answer, once per ask, which `ask` names (C70).
    case volumeUnanswered(attempt: UInt64, level: Double, ask: UInt64)
    case commandFailed(attempt: UInt64, error: CastError?)
    case ended(attempt: UInt64, CastEnd)
    /// The device refused WAV; `format` is loaded instead (C84).
    case formatFallback(attempt: UInt64, format: Int32, detail: String = "")
    /// Diagnostics, rebuffering and the stream's own log: for the debug log only.
    case note(attempt: UInt64, String)
    /// The playing group's member list changed; empty while none is known.
    case members(attempt: UInt64, [CastMember])
    /// A line about a Cast group for the debug log.
    case groupLog(String)
    /// A line for the debug log: the certificates file couldn't be read or written.
    case log(String)
    /// The device didn't prove it's genuine and plays anyway; `detail` is the debug log line (C131, C132).
    case unauthenticated(attempt: UInt64, detail: String)
    case memoryChanged
    case discoveryStopped
    /// The sender stopped working; `detail` names where it panicked, or "".
    case failed(detail: String)

    var attempt: UInt64? {
        switch self {
        case .started(let a, _), .formatFallback(let a, _, _), .playing(let a), .paused(let a), .connectFailed(let a, _, _, _),
             .recovering(let a, _), .recovered(let a), .reloaded(let a), .volume(let a, _, _), .commandFailed(let a, _),
             .volumeUnanswered(let a, _, _), .ended(let a, _), .note(let a, _), .members(let a, _),
             .unauthenticated(let a, _):
            return a
        case .groupLog, .log, .memoryChanged, .discoveryStopped, .failed:
            return nil
        }
    }

    /// Copies `raw` right away: its strings last only until the next
    /// `asc_cast_next_event`; `members` reads the playing group's list for a
    /// members event. Nil for a kind this build doesn't know.
    init?(_ raw: AscCastEvent, members: () -> [CastMember] = { [] }) {
        var underruns = CastUnderruns()
        self.init(raw, members: members, underruns: &underruns)
    }

    /// As above; `underruns` keeps each attempt's last underrun count, so a
    /// diagnostics line shows what changed since the previous one.
    init?(_ raw: AscCastEvent, members: () -> [CastMember], underruns: inout CastUnderruns) {
        let a = raw.attempt
        let detail = raw.detail.map { String(cString: $0) } ?? ""
        let error = CastError(raw.error)
        switch raw.kind {
        case ASC_CAST_EVENT_STARTED: self = .started(attempt: a, format: raw.format)
        case ASC_CAST_EVENT_PLAYING:
            underruns.forget(a)
            self = .playing(attempt: a)
        case ASC_CAST_EVENT_PAUSED: self = .paused(attempt: a)
        case ASC_CAST_EVENT_CONNECT_FAILED:
            self = .connectFailed(attempt: a, error: error, retryMs: raw.retry_ms, detail: detail)
        case ASC_CAST_EVENT_RECOVERING: self = .recovering(attempt: a, detail: detail)
        case ASC_CAST_EVENT_RECOVERED: self = .recovered(attempt: a)
        case ASC_CAST_EVENT_RELOADED: self = .reloaded(attempt: a)
        case ASC_CAST_EVENT_VOLUME:
            self = .volume(attempt: a, CastVolume(level: raw.level, muted: raw.muted, fixed: raw.volume_fixed,
                                                  step: raw.step), answersMute: raw.answers_mute)
        case ASC_CAST_EVENT_VOLUME_UNANSWERED:
            self = .volumeUnanswered(attempt: a, level: raw.level, ask: raw.ask)
        case ASC_CAST_EVENT_COMMAND_FAILED: self = .commandFailed(attempt: a, error: error)
        case ASC_CAST_EVENT_ENDED:
            let end: CastEnd
            switch raw.reason {
            case ASC_CAST_END_STOPPED: end = .stopped
            case ASC_CAST_END_TAKEN_OVER: end = .takenOver
            case ASC_CAST_END_DESELECTED: end = .deselected
            case ASC_CAST_END_QUIET: end = .quiet
            case ASC_CAST_END_IN_USE: end = .leftAlone(standby: false, detail: detail)
            case ASC_CAST_END_STANDBY: end = .leftAlone(standby: true, detail: detail)
            default: end = .failed(error, detail: detail)
            }
            underruns.forget(a)
            self = .ended(attempt: a, end)
        case ASC_CAST_EVENT_REBUFFERING: self = .note(attempt: a, "the device ran dry")
        case ASC_CAST_EVENT_FORMAT_FALLBACK: self = .formatFallback(attempt: a, format: raw.format, detail: detail)
        case ASC_CAST_EVENT_DIAGNOSTICS:
            let silence = underruns.since(attempt: a, total: raw.underrun_frames)
            // A zero-filled event carries no lag; the core sends -1 for an unknown one.
            let lag = raw.receiver_lag_ms > 0 ? String(format: ", device lag %.0f ms", raw.receiver_lag_ms) : ""
            let seen = detail.isEmpty ? "" : ", " + detail
            self = .note(attempt: a, String(format: "drift %.0f ms, queued %.0f ms", raw.drift_ms, raw.queued_ms)
                + lag + seen + ", underrun silence \(silence) frames since the previous line")
        case ASC_CAST_EVENT_STREAM: self = .note(attempt: a, "stream: " + detail)
        case ASC_CAST_EVENT_MEMBERS: self = .members(attempt: a, members())
        case ASC_CAST_EVENT_GROUP_LOG: self = .groupLog(detail)
        case ASC_CAST_EVENT_LOG: self = .log(detail)
        case ASC_CAST_EVENT_UNAUTHENTICATED: self = .unauthenticated(attempt: a, detail: detail)
        case ASC_CAST_EVENT_CERTIFICATE_CHANGED:
            self = .note(attempt: a, "the device's certificate changed from " + detail)
        case ASC_CAST_EVENT_MEMORY_CHANGED: self = .memoryChanged
        case ASC_CAST_EVENT_DISCOVERY_STOPPED: self = .discoveryStopped
        case ASC_CAST_EVENT_FAILED: self = .failed(detail: detail)
        default: return nil
        }
    }
}

/// The underrun silence each attempt reported last. The core counts it from
/// the stream's `LOAD`, which a playing event marks, so that event resets it.
struct CastUnderruns {
    private var last: [UInt64: UInt64] = [:]

    /// The frames `attempt` counted since its previous report; a count that
    /// went down was restarted, so all of it is new.
    mutating func since(attempt: UInt64, total: UInt64) -> UInt64 {
        let before = last[attempt] ?? 0
        last[attempt] = total
        return total >= before ? total - before : total
    }

    mutating func forget(_ attempt: UInt64) {
        last[attempt] = nil
    }
}

extension CastDeviceChange {
    /// Copies `raw` right away (its strings last only until the next
    /// `asc_cast_next_device`), with the offset the memory holds for it.
    init?(_ raw: AscCastDevice, offsetMs: (String) -> Double?) {
        let id = raw.id.map { String(cString: $0) } ?? ""
        guard !id.isEmpty else { return nil }
        let device = CastDevice(id: id, name: raw.name.map { String(cString: $0) } ?? "",
                                model: raw.model.map { String(cString: $0) } ?? "",
                                group: raw.flags & UInt32(ASC_CAST_FLAG_GROUP) != 0,
                                offline: raw.flags & UInt32(ASC_CAST_FLAG_OFFLINE) != 0,
                                manual: raw.flags & UInt32(ASC_CAST_FLAG_MANUAL) != 0,
                                product: ProductKind(raw: raw.product))
        switch raw.event {
        case ASC_CAST_APPEARED:
            let former = raw.former.map { String(cString: $0) } ?? ""
            self = .appeared(device, offsetMs: offsetMs(id), former: former.isEmpty ? nil : former,
                             offsetMoved: raw.flags & UInt32(ASC_CAST_FLAG_OFFSET_MOVED) != 0)
        case ASC_CAST_CHANGED: self = .changed(device, offsetMs: offsetMs(id))
        case ASC_CAST_GONE: self = .gone(id: id)
        default: return nil
        }
    }

    var logLine: String {
        func describe(_ d: CastDevice, _ offset: Double?) -> String {
            "\(d.name) (\(d.id))" + (d.model.isEmpty ? "" : ", \(d.model)") + (d.group ? ", a group" : "")
                + (d.product == .unknown ? "" : ", kind \(d.product)")
                + (d.offline ? ", offline" : "") + (offset.map { ", offset \(Int($0)) ms" } ?? "")
        }
        switch self {
        case .appeared(let d, let offset, let former, _):
            return "appeared: " + describe(d, offset) + (former.map { ", was \($0)" } ?? "")
        case .changed(let d, let offset): return "changed: " + describe(d, offset)
        case .gone(let id): return "gone: \(id)"
        }
    }
}

/// The device the user selected, or none, as the sender is told of it (C108).
struct CastSelection: Equatable {
    let id: String?
}

/// Why `asc_cast_start` refused, as a notice.
enum CastRefusal {
    static func problem(_ code: Int32) -> CastProblem {
        switch code {
        case ASC_CAST_REFUSED_BUSY: return .busy
        default: return .notResponding
        }
    }
}

/// A Cast speaker's row beyond the name, volume and offset.
struct CastRow: Equatable {
    var status: CastStatus
    /// The device reports itself muted.
    var muted: Bool
    /// The device's volume can't be changed from here.
    var volumeFixed: Bool
    /// A Cast group's members; nil for a single device.
    var group: CastGroupMembers?
    /// Added by address and not found by a browse yet (C18).
    var manual = false
    /// Added by address, so Remove can forget the address.
    var removable = false
    /// The device's own volume step, 0 to 1; 0 while it reports none (C69).
    var volumeStep = 0.0
    /// A session runs or starts: the volume, Mute and Resync reach the device.
    var live: Bool { status != .idle }
    /// The row menu and the button under the volume offer Mute; a fixed volume has none (C68).
    var offersMute: Bool { live && !volumeFixed }
    /// Resync's accessibility identifiers, fixed so a user's UI script finds it whatever the button order.
    static let resyncButtonID = "audiosync.cast.resync"
    static let resyncMenuItemID = "audiosync.cast.resync.menu"
}

/// What the speaker list says about Google Cast while it lists none.
enum CastListState: Equatable {
    /// Nothing to say: speakers are listed, or the search hasn't started.
    case quiet
    case searching
    case noneFound
    case failed
}

/// What the app does to the sender next.
enum CastPlan: Equatable {
    case none
    case start(String)
    case stop
}

/// What the app does after an event or a start's answer.
enum CastOutcome: Equatable {
    /// The row changed: refresh the views.
    case changed
    /// The device plays: whatever went wrong is over.
    case playing(String)
    /// The device went off on its own; a notice says why when `problem` is set.
    case turnedOff(String, problem: CastProblem?)
    /// The device stays on, with a notice about `problem`.
    case warned(String, problem: CastProblem)
    /// Send this level, 0 to 1, to the device: its session starts at zone
    /// × own level (C105). The row changed too.
    case setVolume(Double)
    case memoryChanged
    /// The sender stopped working; `wasOn`: the speaker that was on, now off.
    case senderFailed(wasOn: String?)
    /// The device stays on and let go, waiting for sound; `quietEnd`: after
    /// an outage while Quiet (C141), not found in use or in standby (C152).
    case waiting(String, quietEnd: Bool)
}

/// The lasting-sound policy of the Cast speaker while no AirPlay sender
/// runs one for every speaker (S481, S482). Times are in uptime seconds.
final class SoundWait {
    private let wait: OpaquePointer?

    init(at now: TimeInterval) { wait = asc_sound_wait_create(now) }

    deinit { asc_sound_wait_destroy(wait) }

    /// Takes the source's peak since the last call; true once fresh sound has lasted.
    func heard(_ peak: Float, at now: TimeInterval) -> Bool { asc_sound_wait_heard(wait, peak, now) }

    /// The speaker waits from now on, after a `quietEnd` for any lasting sound (C141).
    func begin(quietEnd: Bool, at now: TimeInterval) { asc_sound_wait_begin(wait, quietEnd, now) }

    /// The Mac sleeps or woke (S412).
    func setAsleep(_ asleep: Bool, at now: TimeInterval) { asc_sound_wait_set_asleep(wait, asleep, now) }

    /// Whether an outage counts as Quiet now (C141).
    var quiet: Bool { asc_sound_wait_quiet(wait) }
}

struct CastModel {
    /// After this long browsing without a device, the list says none was found.
    static let noneFoundAfter: TimeInterval = 20
    /// The offset range the delay field takes, in ms.
    static let maxOffsetMs: Double = 20_000

    enum Discovery: Equatable {
        case off
        case browsing(since: Date)
        case failed

        /// The search's start once the Mac wakes: the sleep doesn't count
        /// toward the 20 s, as for AirPlay (`AirPlaySearch.sinceAfterWake`).
        func afterWake(now: Date) -> Discovery {
            if case .browsing = self { return .browsing(since: now) }
            return self
        }

        /// The search once a fresh browse runs (S352): a failed one starts
        /// over, so the 20 s count again; a running one keeps its start.
        func afterRebrowse(now: Date) -> Discovery {
            self == .failed ? .browsing(since: now) : self
        }
    }

    struct Attempt: Equatable {
        let number: UInt64
        var device: String
        var status: CastStatus
        /// The `ASC_CAST_FORMAT_` code it plays in; 0 until the session reports it.
        var format: Int32 = 0
        /// Whether the session reported the device's volume yet (C104).
        var heardVolume = false
        var connectFailures = 0
        /// The device's own mute while one the user asked for shows, until its next
        /// status or a level sent, whose refusal can't be told from the mute's.
        var reportedMute: Bool?
        /// Its device gave no answer: it goes on only while that holds and music plays (S339).
        var asksOn = false
    }

    /// The connect failures before a first connect that turn the device off (C80).
    static let failuresBeforeOff = 3
    /// From the Mac's will-sleep notice to its wake: a connect failure doesn't
    /// count toward turning the device off (S412).
    var asleep = false

    var discovery = Discovery.off
    private(set) var devices: [String: CastDevice] = [:]
    /// The one device the user turned on.
    private(set) var enabled: String? {
        didSet {
            guard enabled != oldValue else { return }
            (letGo, picked) = (false, nil)
            if let kept = keptRow, let row = devices.removeValue(forKey: kept) { rememberNames([kept: row]) }
            keptRow = nil
        }
    }
    /// The device that is on is let go, released when nothing plays or
    /// waiting for sound: it stays on and runs no session (S482, S483, C142).
    var letGo = false {
        didSet {
            (owed, silent) = (false, false)
            if !letGo { (taken, standby) = (false, false) }
        }
    }
    /// The let-go device was taken back while it was off the network: it
    /// waits for sound on its return (S339).
    private var owed = false
    /// A start nobody clicked got no answer from it: it counts as off the
    /// network until it is announced again (C80, S339).
    private var silent = false
    /// The sound policy is Quiet, or none said yet (S481).
    var quiet = true
    /// The device the sender no longer lists whose row stays, offline, for
    /// as long as it is on (S339).
    private var keptRow: String?
    /// The let-go device waits for sound: its row says another device uses
    /// it (S482).
    var taken = false
    /// It waits because its last start found it in standby, which its row
    /// says instead (C152).
    private(set) var standby = false
    /// When the user picked the device that is on, until a start uses that up
    /// yet (C151).
    private var picked: ContinuousClock.Instant?
    /// Whether that pick asked for the latest start.
    private var clicked = false
    /// The device saved as on at the last quit: it turns on once listed,
    /// unless the user switched a Cast speaker on first (C112).
    var savedOn: String?
    /// The selection the sender was last told of; nil until it heard one.
    private var namedSelection: CastSelection?
    /// The current session; its events are the only ones that count.
    private(set) var attempt: Attempt?
    /// A start sent to the sender whose attempt number hasn't come back yet.
    private(set) var starting: String?
    /// Each device's volume as its latest status reports it.
    private(set) var volumes: [String: CastVolume] = [:]
    /// An own level the user set that no status has answered yet.
    private(set) var requested: (id: String, level: Double)?
    /// A change from elsewhere cleared this device's request while levels it
    /// sent were still awaited: their answers are what it now plays.
    private var outrun: String?
    /// Each device's own level, at least 0 and possibly above 1, which the
    /// zone scales (C104).
    private(set) var levels: [String: Double] = [:]
    /// A level set on the device while its zone is 0, which its row shows
    /// until its own level or zone moves or the session ends (S415).
    private var held: (id: String, level: Double)?
    /// The zone level, 0 to 1, of each device in a zone (S249); one not here
    /// is in no zone.
    private(set) var zoneLevels: [String: Double] = [:]
    /// The levels sent in this session that no status has answered yet,
    /// oldest first, each with its number in `sends` and the sender's ask id,
    /// 0 until `volumeAsked` brings it; a drag sends one every 100 ms at most (C70).
    private var unanswered: [(send: UInt64, ask: UInt64, level: Double)] = []
    /// How many levels the model handed out to send; the latest one's number.
    private(set) var sends: UInt64 = 0
    /// A level a re-key left to send once (S341).
    private var levelDue: Double?
    private var offsetCopiedTo: String?
    // Room for every level of a fast drag sent before its first answer arrives.
    private static let maxUnanswered = 256
    /// The offset the device memory holds, per device, in ms. 0 ms counts as
    /// none: the sender can't forget an offset, so Undo leaves 0 ms behind.
    private(set) var offsets: [String: Double] = [:]
    /// Devices whose offset the app wrote this run. Their memory reads are
    /// ignored, since one taken before the write can arrive after it.
    private var offsetsWritten: Set<String> = []
    /// The memory file was there at launch but couldn't be read: 0 ms on a
    /// device without an offset is stored, or the file's offset would merge in.
    var memoryUnread = false
    /// The playing group's members as its session last reported them; nil
    /// until it does, and once the session is over.
    private(set) var members: [CastMember]?
    /// How the sender's ID of a device added by address starts.
    static let manualPrefix = "manual:"
    /// The address each device added by hand was added with, by ID.
    private(set) var manualAddresses: [String: CastManualAddress] = [:]
    /// Devices added by hand that the user removed: a change the sender
    /// queued before it dropped one doesn't bring the row back.
    private(set) var removedManual: Set<String> = []
    /// The `id` a browse found at each address added by hand, by
    /// `CastManualAddress.text`, kept from one launch to the next (C18).
    var foundIDs: [String: String] = [:]
    /// The saved `id` each device added by hand is listed under, by the
    /// sender's `manual:` ID, until a browse finds it again.
    private var listedUnder: [String: String] = [:]
    /// The sender's `manual:` ID of a saved listing that a browse at another
    /// address ended, by the saved `id`: its changes are left out, and
    /// Remove still takes it back.
    private var stranded: [String: String] = [:]
    /// The address of a device added by hand that a browse found and then
    /// lost, for the sender to list again (S341).
    private var relistDue: CastManualAddress?
    /// The name each device had when it left the list in this run.
    private(set) var goneNames: [String: String] = [:]
    /// Devices another app took over, until the user turns one on again.
    private(set) var takenOver: Set<String> = []
    /// A browsed device turned off by leaving the list with no session, and
    /// when, until a device appears or changes, the sender fails or one goes on.
    private var leftOn: (device: CastDevice, at: Date)?
    /// The sender reports its browsed devices gone just before discovery
    /// stops: one that left earlier keeps its not-responding notice.
    private static let goneBurstLasts: TimeInterval = 5

    /// The devices listed, by name.
    var rows: [String] {
        devices.values.sorted { a, b in
            switch a.name.compare(b.name, options: [.caseInsensitive, .numeric]) {
            case .orderedAscending: return true
            case .orderedDescending: return false
            case .orderedSame: return a.id < b.id
            }
        }.map(\.id)
    }

    /// `.changed` when the change altered what the list shows, `.turnedOff`
    /// when the device that is on left it with no session; else nil.
    @discardableResult
    mutating func apply(_ change: CastDeviceChange, now: Date = Date()) -> CastOutcome? {
        switch change {
        case .appeared(let device, let offset, _, _), .changed(let device, let offset):
            leftOn = nil
            if removedManual.contains(device.id) { return nil }
            if case .appeared(_, _, let former?, _) = change { levelDue = identified(former, as: device.id) }
            if savedOn == device.id && !device.offline {
                savedOn = nil
                if enabled == nil { enabled = device.id }
            }
            if let offset, !offsetsWritten.contains(device.id) { offsets[device.id] = offset > 0 ? offset : nil }
            if enabled == device.id, devices[device.id]?.offline != false { silent = false }
            let changed = devices[device.id] != device
            devices[device.id] = device
            goneNames[device.id] = nil
            if keptRow == device.id { keptRow = nil }
            if owed, away == nil, enabled == device.id {
                (owed, taken, standby) = (false, true, false)
                return .waiting(device.id, quietEnd: true)
            }
            return changed ? .changed : nil
        case .gone(let id):
            // One in a session may still be let go as that ends (S339).
            if enabled == id, letGo || isLive(id), devices[id]?.manual == false, manualAddresses[id] == nil {
                devices[id]?.offline = true
                keptRow = id
                return .changed
            }
            let removed = devices.removeValue(forKey: id)
            if let name = removed?.name, !name.isEmpty { goneNames[id] = name }
            if removed?.manual == false, let address = manualAddresses[id] {
                relistDue = address
                return .changed
            }
            // One added by address leaves only when a browse finds it, which moves it to its ID (C18).
            if enabled == id, !isLive(id), removed?.manual != true {
                enabled = nil
                leftOn = removed.map { (device: $0, at: now) }
                return .turnedOff(id, problem: .notResponding)
            }
            return removed == nil ? nil : .changed
        }
    }

    func status(of id: String) -> CastStatus {
        if away == id { return .idle }
        return attempt?.device == id ? attempt!.status : (starting == id ? .connecting : .idle)
    }

    /// A session runs or starts for `id`: its volume, Mute and Resync reach it.
    func isLive(_ id: String) -> Bool { status(of: id) != .idle }

    /// The slider position, 0 to 100: a fixed volume's reported level, else
    /// the own level the user set until a status answers it, else the one
    /// kept, else the reported level.
    func volume(of id: String) -> Double { knownVolume(of: id) ?? 100 }

    /// `volume(of:)`, nil while no status reported a level and the user set
    /// none; it may pass 100 (S415).
    func knownVolume(of id: String) -> Double? {
        let fixed = volumes[id].flatMap { $0.fixed ? $0.level : nil }
        return (fixed ?? ownLevel(of: id) ?? volumes[id]?.level).map { max(0, $0 * 100) }
    }

    private func ownLevel(of id: String) -> Double? {
        requested?.id == id ? requested!.level : levels[id]
    }

    /// The whole number the row shows, 0 to 100: the level the device gets (S415).
    func rowVolume(of id: String) -> Double {
        // S290's rounding down, which AirPlay rows use too.
        asc_airplay_row_level(deviceLevel(of: id) * 100)
    }

    /// A fixed volume's reported level, else a level held at zone 0, else
    /// zone × own, else the reported level, else 1.
    private func deviceLevel(of id: String) -> Double {
        // Nothing reaches a fixed volume (C68), so zone × own would be a guess.
        if let reported = volumes[id], reported.fixed { return reported.level }
        return levelSet(of: id) ?? volumes[id]?.level ?? 1
    }

    /// A level held at zone 0, else zone × own, which a session starts at
    /// (C105); nil while the own level isn't known.
    func levelSet(of id: String) -> Double? {
        if let held, held.id == id { return held.level }
        return ownLevel(of: id).map { asc_cast_zone_level(zone(of: id), $0) }
    }

    /// The level `id` is heard at through its zone at `zone`, both 0 to 100
    /// (S518); nil while its own level isn't known.
    func levelHeard(_ id: String, zone: Double) -> Double? {
        if let held, held.id == id { return held.level * 100 }
        return ownLevel(of: id).map { asc_airplay_device_level($0 * 100, zone) }
    }

    func offset(of id: String) -> Double { offsets[id] ?? 0 }

    /// Offline or taken over by another app: a zone click and Only This
    /// Speaker leave it off (S246).
    func cantStartNow(_ id: String) -> Bool { devices[id]?.offline == true || takenOver.contains(id) }

    /// A browse found the device added by address as `old` under its `id`
    /// (C18), and the sender moved its session there: what the app holds
    /// about it moves too, so it stays on and playing, and Remove still
    /// forgets its address.
    private mutating func identified(_ old: String, as new: String) -> Double? {
        // A session already under the new ID plays through that ID's zone, not the address's (S341).
        let playedZone = attempt.map { zone(of: $0.device) } ?? 1
        if let address = manualAddresses.removeValue(forKey: old) {
            manualAddresses[new] = address
            foundIDs[address.text] = new
        }
        if takenOver.remove(old) != nil { takenOver.insert(new) }
        let waits = enabled == old && (attempt == nil || silent)
        if waits, let own = levels[old] {
            // It starts at the level its row shows (S341).
            let from = zone(of: old), to = zoneLevels[new] ?? from
            if from != to { levels[old] = asc_cast_zone_own_level(asc_cast_zone_level(from, own), to, own) }
        }
        if enabled == old {
            // The same speaker: one let go stays so until sound or the user takes it back (S339, S482),
            // and a pick stays one under the new ID (C151).
            let (wasLetGo, wasOwed, wasTaken, wasStandby, pick) = (letGo, owed, taken, standby, picked)
            enabled = new
            letGo = wasLetGo
            owed = wasOwed
            taken = wasTaken
            standby = wasStandby
            picked = pick
        }
        if savedOn == old { savedOn = new }
        if starting == old { starting = new }
        // A level the ID already has stays only when the speaker is off (S341).
        if let level = levels.removeValue(forKey: old), attempt?.device == old || waits || levels[new] == nil {
            levels[new] = level
        }
        let reportedUnderNew = attempt?.device == new && attempt?.heardVolume == true
        if attempt?.device == old { attempt?.device = new }
        if let volume = volumes.removeValue(forKey: old), !reportedUnderNew { volumes[new] = volume }
        if let level = zoneLevels.removeValue(forKey: old), zoneLevels[new] == nil { zoneLevels[new] = level }
        if let wanted = requested, wanted.id == old { requested = (new, wanted.level) }
        if outrun == old { outrun = new }
        if let level = held?.level, held?.id == old { held = (new, level) }
        // As the sender: it moves the offset over none or 0 ms (a cleared one), and keeps any other.
        if offsets[new] == nil, let offset = offsets.removeValue(forKey: old) { offsets[new] = offset }
        return keptLoudness(new, playedZone: playedZone)
    }

    /// The session's own level rescaled so zone × own still gives what it
    /// played in `playedZone` (S341); the level to send when the new zone
    /// can't give it, which is only at zone 0, where it sends 0.
    private mutating func keptLoudness(_ id: String, playedZone: Double) -> Double? {
        let zone = self.zone(of: id)
        guard attempt?.device == id, zone != playedZone, let own = ownLevel(of: id) else { return nil }
        let played = held?.level ?? asc_cast_zone_level(playedZone, own)
        held = nil
        let kept = asc_cast_zone_own_level(played, zone, own)
        if requested?.id == id { requested = (id, kept) } else { levels[id] = kept }
        if asc_cast_level_answers(asc_cast_zone_level(zone, kept), played) { return nil }
        return levelToSend(id, own: kept)
    }

    /// The level a re-key left to send, once; nil when none is due.
    mutating func takeLevelDue() -> Double? {
        defer { levelDue = nil }
        return levelDue
    }

    /// The address to give the sender again, once; nil when none is due.
    mutating func takeRelistDue() -> CastManualAddress? {
        defer { relistDue = nil }
        return relistDue
    }

    /// The sender couldn't list again the address of `id` that a browse
    /// lost: one still on with no row goes off, as any device gone is (S339).
    mutating func relistFailed(_ id: String) -> CastOutcome? {
        guard enabled == id, devices[id] == nil, !isLive(id) else { return nil }
        enabled = nil
        return .turnedOff(id, problem: .notResponding)
    }

    /// The device whose offset the sender copied from a saved one, to clear
    /// in the sender's memory once; nil when none is due.
    mutating func takeCopiedOffset() -> String? {
        defer { offsetCopiedTo = nil }
        return offsetCopiedTo
    }

    /// The sender listed `id` for an address the user added: it shows again
    /// if it was removed, under the `id` a browse found at the address
    /// before, if any. Returns the address it had before, if another one.
    @discardableResult
    mutating func addedManually(_ id: String, address: CastManualAddress) -> CastManualAddress? {
        removedManual.remove(id)
        let found = id.hasPrefix(Self.manualPrefix) ? foundIDs[address.text] : nil
        let browsed = found.flatMap { devices[$0] }?.manual == false
        if let found, !browsed, let earlier = listedUnder.first(where: { $0.value == found && $0.key != id })?.key {
            // Two stored addresses of one device: the later lists it, and the earlier stays saved, stranded.
            endListing(earlier)
            removedManual.insert(earlier)
            stranded[found] = earlier
        }
        listedUnder[id] = browsed ? nil : found
        if let found, browsed {
            // A browse already lists the saved `id`, at another address.
            removedManual.insert(id)
            stranded[found] = id
        }
        let before = manualAddresses.updateValue(address, forKey: found ?? id)
        return before == address ? nil : before
    }

    /// Add by Address listed `id` at `address`: `list` keeps the address,
    /// in place of an earlier one of the same device, also when a browse
    /// lists it already, so it comes back once multicast DNS fails (C18).
    mutating func keep(_ address: CastManualAddress, addedAs id: String, in list: inout CastManualList) {
        if !id.hasPrefix(Self.manualPrefix) { foundIDs[address.text] = id }
        if let before = addedManually(id, address: address) { list.remove(before) }
        list.add(address)
    }

    /// A change the sender reported, with the device under the ID it is
    /// listed by. A browse that finds it ends the saved listing; another
    /// speaker found at the address is listed as a new one.
    mutating func listed(_ change: CastDeviceChange) -> CastDeviceChange {
        switch change {
        case .appeared(let device, let offset, let former, let offsetMoved):
            if let former, let saved = listedUnder[former] {
                endListing(former)
                if saved != device.id, let address = manualAddresses.removeValue(forKey: saved) {
                    // Another speaker answers at the address: it takes the address, not the saved one's place.
                    manualAddresses[device.id] = address
                    foundIDs[address.text] = device.id
                    if enabled == saved { (enabled, savedOn) = (nil, saved) }
                }
                // The sender's re-key copied the saved one's offset to the other speaker.
                let copied = saved != device.id && offsetMoved
                if copied { offsetCopiedTo = device.id }
                return .appeared(device, offsetMs: copied ? nil : offset, former: nil)
            }
            strandListing(of: device.id)
            return .appeared(relisted(device), offsetMs: offset, former: former, offsetMoved: offsetMoved)
        case .changed(let device, let offset):
            strandListing(of: device.id)
            return .changed(relisted(device), offsetMs: offset)
        case .gone(let id): return .gone(id: listedUnder[id] ?? id)
        }
    }

    private mutating func endListing(_ senderID: String) {
        listedUnder[senderID] = nil
        // The sender still holds the `manual:` ID as the selection (C108).
        namedSelection = nil
    }

    /// A browse lists the saved `id` itself, at another address.
    private mutating func strandListing(of id: String) {
        guard listedUnder[id] == nil, let senderID = listedUnder.first(where: { $0.value == id })?.key else { return }
        endListing(senderID)
        removedManual.insert(senderID)
        stranded[id] = senderID
    }

    private func relisted(_ device: CastDevice) -> CastDevice {
        guard let id = listedUnder[device.id] else { return device }
        return CastDevice(id: id, name: device.name, model: device.model, group: device.group,
                          offline: device.offline, manual: device.manual, product: device.product)
    }

    /// The ID the sender knows the listed device `id` by.
    func senderID(of id: String) -> String { listedUnder.first { $0.value == id }?.key ?? id }

    /// Where an offset for `id` is written: under the sender's ID too while
    /// it is listed under a saved `id`, so a browse that finds it keeps it.
    func offsetIDs(of id: String) -> [String] {
        let sender = senderID(of: id)
        return sender == id ? [id] : [id, sender]
    }

    /// The sender's IDs of the listed `id`, for Remove to take back: its own, whose
    /// typed addresses the sender forgets, and the `manual:` ones behind it.
    func manualSenderIDs(of id: String) -> [String] {
        if id.hasPrefix(Self.manualPrefix) { return [id] }
        return [id] + listedUnder.filter { $0.value == id }.map(\.key) + (stranded[id].map { [$0] } ?? [])
    }

    /// The user's Remove on a device added by address. One no browse found
    /// must be off already, and leaves the list; one a browse found stays,
    /// and only its address is forgotten. Returns that address.
    mutating func removeManual(_ id: String) -> CastManualAddress? {
        let unfound = devices[id]?.manual == true
        guard !(unfound && enabled == id), let address = manualAddresses.removeValue(forKey: id) else { return nil }
        foundIDs[address.text] = nil
        stranded[id] = nil
        goneNames[id] = nil
        if unfound {
            // The sender's own ID: the saved `id` stays free for a browse to list.
            removedManual.insert(senderID(of: id))
            listedUnder = listedUnder.filter { $0.value != id }
            devices.removeValue(forKey: id)
            offsets.removeValue(forKey: id)
            if savedOn == id { savedOn = nil }
        }
        return address
    }

    /// After Remove on `id`: the texts of its other saved addresses, which a
    /// later one stranded, forgotten too.
    mutating func forgetAddresses(of id: String) -> [String] {
        let texts = foundIDs.filter { $0.value == id }.map(\.key)
        for text in texts { foundIDs[text] = nil }
        return texts
    }

    /// Whether a device is on, not away, not waiting for sound, and its session isn't reconnecting (S162).
    var canBeHeard: Bool { enabled.map { status(of: $0) != .reconnecting && away == nil && !taken } ?? false }

    /// The device that is on while it is let go and off the network, or
    /// never answered: it blocks no other (S339).
    var away: String? { letGo ? enabled.flatMap { devices[$0]?.offline == false && !silent ? nil : $0 } : nil }

    /// Whether a pick starts `id`, on already: it waits because another
    /// device has it, it is in standby, or it is listed and gave no answer
    /// (S339, S482).
    func yielded(_ id: String) -> Bool { enabled == id && taken && devices[id]?.offline == false }

    /// The device that is on while its session plays, a group included: the
    /// one Cast row a calibration run measures.
    var playingDevice: String? {
        guard let id = enabled, status(of: id) == .playing else { return nil }
        return id
    }

    /// The `ASC_CAST_FORMAT_` code the session plays in; 0 while none reported one.
    var playingFormat: Int32 { attempt?.format ?? 0 }

    /// The user turns `id` on, a group like any device: refused while
    /// another one is on, a member of the group that is on included (C2, C99).
    mutating func turnOn(_ id: String) -> CastProblem? {
        if let other = enabled, other != id, away == nil { return .busy }
        enabled = id
        leftOn = nil
        savedOn = nil
        takenOver.remove(id)
        let startsAfresh = silent || (attempt?.device ?? starting) != id
        takeBack()
        picked = !letGo && startsAfresh ? .now : nil
        return nil
    }

    /// The user starts the stream: that picks a device that is on and not
    /// waiting (C151).
    mutating func pick() {
        if enabled != nil, attempt == nil, starting == nil, !letGo { picked = .now }
    }

    /// Whether the user asked for the start that is due now. A pick is for
    /// now: a device listed later is looked at first (C151).
    mutating func takePick(streaming: Bool, at now: ContinuousClock.Instant = .now) -> Bool {
        guard streaming, !letGo, attempt == nil, starting == nil else { return false }
        defer { picked = nil }
        // As long as the core lets a click hold, on a clock that goes on through a sleep.
        clicked = picked.map { $0.duration(to: now) < .seconds(30) } ?? false
        return clicked
    }

    /// What a new AirPlay sender's lasting-sound policy is told of the
    /// device that is on: its app ID, and whether it waits, let go.
    func policyJoin() -> (appID: String, waiting: Bool)? {
        enabled.map { (CastID.app($0), letGo && (!owed || silent)) }
    }

    /// The let-go device comes back now, or waits for sound once it is back
    /// on the network (S339).
    mutating func takeBack() {
        silent = false
        if away == nil { letGo = false } else { owed = true }
    }

    /// The device let go comes back. Returns whether one was.
    mutating func soundLasted() -> Bool {
        defer { takeBack() }
        return letGo
    }

    /// The user turns `id` off, or lets go of it while it waits to come back
    /// on (C112). Returns whether it was on.
    @discardableResult
    mutating func turnOff(_ id: String) -> Bool {
        if savedOn == id { savedOn = nil }
        guard enabled == id else { return false }
        enabled = nil
        return true
    }

    /// A session runs while its device is on and streaming is on, whatever
    /// discovery says meanwhile; a new one starts once the device is listed
    /// and online. Nothing new while a start waits for its number. A listed
    /// device that gave no answer is asked on while music plays (S339).
    func plan(streaming: Bool) -> CastPlan {
        let askOn = silent && !quiet && enabled.map { devices[$0]?.offline == false } == true
        let wanted = streaming && (!letGo || askOn)
        if let attempt, enabled != attempt.device || !wanted || (attempt.asksOn && !askOn) { return .stop }
        guard attempt == nil, starting == nil, wanted, let id = enabled,
              let device = devices[id], !device.offline else { return .none }
        return .start(id)
    }

    mutating func startSent(_ id: String) { starting = id }

    mutating func stopSent() {
        attempt = nil
        requested = nil
        outrun = nil
        held = nil
        unanswered = []
        members = nil
    }

    /// What a group's row says about its members, a listed single device by
    /// its row's `name`, any other by the group's name for it (C95); nil
    /// for a single device. A list arrives before the stream plays (C94), so
    /// one that is still missing once it connected is unknown.
    func groupMembers(of id: String, name: (String) -> String) -> CastGroupMembers? {
        guard devices[id]?.group == true else { return nil }
        guard attempt?.device == id else { return .notReported }
        let names = (members ?? []).map { member -> String in
            guard let device = devices[member.id], !device.group, !device.manual else { return member.name }
            return name(member.id)
        }.filter { !$0.isEmpty }
        if !names.isEmpty { return .known(names) }
        return attempt?.status == .connecting ? .notReported : .unknown
    }

    /// The selection to name to the sender, nil while it already knows it:
    /// the list's cap keeps the selected device even while nothing plays (C108).
    mutating func selectionToName() -> CastSelection? {
        let current = CastSelection(id: enabled)
        guard namedSelection != current else { return nil }
        namedSelection = current
        return current
    }

    /// `asc_cast_start`'s answer for `id`: its attempt number, 0 when it
    /// refused with `refusal`. A refused device goes off.
    mutating func started(_ id: String, attempt number: UInt64, refusal: Int32) -> CastOutcome {
        // A browse may have found it under its own ID since the start went out (S341).
        let id = starting ?? id
        starting = nil
        guard number != 0 else {
            if enabled == id { enabled = nil }
            return .turnedOff(id, problem: CastRefusal.problem(refusal))
        }
        attempt = Attempt(number: number, device: id, status: .connecting, asksOn: silent)
        return .changed
    }

    /// Takes in one event. One of an attempt that isn't the current one is
    /// dropped (nil), as is one that changes nothing shown.
    mutating func apply(_ event: CastEvent, now: Date = Date()) -> CastOutcome? {
        switch event {
        case .memoryChanged: return .memoryChanged
        case .groupLog: return nil
        case .discoveryStopped:
            discovery = .failed
            // The sender keeps the device in a session, a start included, and those added by address.
            let kept = devices.filter { $0.key == attempt?.device || $0.key == starting || $0.value.manual }
            rememberNames(devices.filter { kept[$0.key] == nil })
            devices = kept
            // A browsed device that is on but unlisted can't come back until AudioSync starts again.
            // The sender reports its browsed devices gone first, so one turned off that way gets this notice too.
            let burst = leftOn.flatMap { now.timeIntervalSince($0.at) < Self.goneBurstLasts ? $0.device.id : nil }
            if let id = enabled ?? burst, devices[id] == nil, starting != id {
                enabled = nil
                leftOn = nil
                return .turnedOff(id, problem: .searchStopped)
            }
            return .changed
        case .failed:
            let wasOn = enabled
            leftOn = nil
            discovery = .failed
            rememberNames(devices)
            devices = [:]
            attempt = nil
            starting = nil
            enabled = nil
            members = nil
            namedSelection = nil
            return .senderFailed(wasOn: wasOn)
        default: break
        }
        guard let current = attempt, event.attempt == current.number else { return nil }
        let id = current.device
        switch event {
        case .started(_, let format):
            attempt?.format = format
            return setStatus(.playing)
        case .formatFallback(_, let format, _):
            attempt?.format = format
            return nil
        case .playing, .recovered, .reloaded:
            return setStatus(.playing)
        case .recovering:
            return setStatus(.reconnecting)
        case .paused:
            return setStatus(.paused)
        case .connectFailed(_, let error, _, _):
            guard current.status == .connecting else { return setStatus(.reconnecting) }
            // A group with no address yet waits for its records (C81), and
            // this Mac's own network says nothing about the device (C80).
            guard !silent, !(error == .noAddress && devices[id]?.group == true), error != .ownNetwork, !asleep
            else { return nil }
            attempt?.connectFailures += 1
            guard attempt?.connectFailures == Self.failuresBeforeOff else { return nil }
            guard clicked else {
                // A router that restarted may bring it back after the Mac (S339).
                letGo = true
                (taken, owed, silent) = (true, true, true)
                attempt?.asksOn = true
                return .waiting(id, quietEnd: false)
            }
            enabled = nil
            return .turnedOff(id, problem: error == .notGenuine ? .notGenuine : .notResponding)
        case .volume(_, let volume, let answersMute):
            attempt?.reportedMute = nil
            return volumeReported(id, volume, answersMute: answersMute)
        case .volumeUnanswered(_, _, let ask):
            volumeUnanswered(id, ask)
            return nil
        case .unauthenticated:
            return .warned(id, problem: .unauthenticated)
        case .members(_, let list):
            guard devices[id]?.group == true, members != list else { return nil }
            members = list
            return .changed
        case .ended(_, let end):
            attempt = nil
            requested = nil
            outrun = nil
            held = nil
            unanswered = []
            members = nil
            switch end {
            case .quiet where enabled == id, .leftAlone where enabled == id:
                letGo = true
                taken = true
                if case .leftAlone(true, _) = end { standby = true }
                return .waiting(id, quietEnd: end == .quiet)
            default: break
            }
            if enabled == id { enabled = nil }
            if end == .takenOver { takenOver.insert(id) }
            return .turnedOff(id, problem: end.problem)
        case .commandFailed(_, .volume?), .commandFailed(_, .volumeFixed?):
            guard let muted = attempt?.reportedMute, volumes[id] != nil else { return nil }
            attempt?.reportedMute = nil
            volumes[id]?.muted = muted
            return .changed
        case .commandFailed, .note, .groupLog, .log, .memoryChanged, .discoveryStopped, .failed:
            return nil
        }
    }

    private mutating func setStatus(_ status: CastStatus) -> CastOutcome? {
        guard let current = attempt, current.status != status else { return nil }
        attempt?.status = status
        if silent {   // it answered (S339)
            attempt?.asksOn = false
            letGo = false
        }
        return status == .playing ? .playing(current.device) : .changed
    }

    /// The user's own level for the device in a session, at least 0 and
    /// possibly above 100, as a preset keeps it. Returns the level to send,
    /// zone × own, 0 to 1 (C104); nil when no session runs for it, the
    /// position isn't a number or the volume is fixed. A device without a
    /// session, off or waiting for one, keeps the level for it (C105, S348).
    mutating func setVolume(_ id: String, position: Double) -> Double? {
        guard position.isFinite else { return nil }
        return setOwn(id, own: max(0, position / 100))
    }

    /// The row moved to `row`, 0 to 100 (S415): the device gets the row and
    /// the own level becomes row ÷ zone. Returns what `setVolume` does; nil,
    /// changing nothing, at zone 0, where the row holds.
    mutating func moveRow(_ id: String, row: Double) -> Double? {
        var own = 0.0
        guard asc_cast_row_move(row, zone(of: id), &own) else { return nil }
        return setOwn(id, own: own)
    }

    private mutating func setOwn(_ id: String, own: Double) -> Double? {
        if !isLive(id) {
            levels[id] = own
            // Its first sound is at this level if it answers now (C105).
            guard attempt?.device == id else { return nil }
        }
        requested = (id, own)
        outrun = nil
        return levelToSend(id, own: own)
    }

    /// Shows a mute the user asked for until the device's next status (C70)
    /// or a refusal; true when the row changes. A fixed volume has no mute (C68).
    mutating func setMuted(_ id: String, _ muted: Bool) -> Bool {
        guard isLive(id), let current = volumes[id], !current.fixed, current.muted != muted else { return false }
        if attempt?.reportedMute == nil { attempt?.reportedMute = current.muted }
        volumes[id]?.muted = muted
        return true
    }

    /// The zone position, 0 to 100, of every device ID in a zone, the rest
    /// being in no zone (S249), with the own positions in `own`, as
    /// `setVolume` takes them, set in the same step. Returns the level to send
    /// to the device in a session: its final one, when its zone changed or
    /// `own` gives it another level than it has (S252, S518); nil when none
    /// runs, the device's own level isn't known yet or its volume is fixed.
    mutating func setZones(_ positions: [String: Double], own: [String: Double] = [:]) -> Double? {
        var new: [String: Double] = [:]
        // A zone at 100 counts too, or its ID would take over the zone of an address found to be it (S341).
        for (id, position) in positions where position.isFinite { new[id] = min(1, max(0, position / 100)) }
        let live = attempt?.device
        let before = live.map { zone(of: $0) }
        var had: [String: Double] = [:]
        for id in own.keys { had[id] = levelSet(of: id) }
        if let held, new[held.id] != zoneLevels[held.id] { self.held = nil }
        zoneLevels = new
        var send: Double?
        for (id, position) in own where position.isFinite {
            let mine = max(0, position / 100)
            if let level = had[id], abs(asc_cast_zone_level(zone(of: id), mine) - level) < Self.sameLevel {
                keepLevel(id, own: mine)
            } else if let level = setVolume(id, position: position) {
                send = level
            }
        }
        if let id = live, own[id] == nil, before != zone(of: id), let mine = ownLevel(of: id) {
            send = levelToSend(id, own: mine)
        }
        return send
    }

    /// Two levels closer than this are one: only the arithmetic differs.
    private static let sameLevel = 1e-9

    /// `own` is the own level behind the level the device already has, or
    /// was sent and hasn't answered yet.
    private mutating func keepLevel(_ id: String, own: Double) {
        if held?.id == id { held = nil }
        if requested?.id == id { requested = (id, own) } else { levels[id] = own }
    }

    /// The zone level of `id`, 1 when it is in no zone.
    private func zone(of id: String) -> Double { zoneLevels[id] ?? 1 }

    /// Zone × `own`, kept to recognize the device's answer; nil for a fixed
    /// volume (C68).
    private mutating func levelToSend(_ id: String, own: Double) -> Double? {
        held = nil
        guard volumes[id]?.fixed != true else { return nil }
        attempt?.reportedMute = nil
        let level = asc_cast_zone_level(zone(of: id), own)
        sends += 1
        if unanswered.isEmpty, let current = volumes[id], asc_cast_volume_answers(level, current.level, current.step) {
            // The device reports only changes, so with nothing in flight this
            // level gets no answer; it is still sent, so it replaces a level the
            // sender holds back.
            levels[id] = own
            if requested?.id == id { requested = nil }
        } else {
            if unanswered.count == Self.maxUnanswered { unanswered.removeFirst() }
            unanswered.append((send: sends, ask: 0, level: level))
        }
        return level
    }

    /// The sender's id for the level handed out as `send`, which its report
    /// on that ask names (C70).
    mutating func volumeAsked(send: UInt64, ask: UInt64) {
        guard let index = unanswered.firstIndex(where: { $0.send == send }) else { return }
        unanswered[index].ask = ask
    }

    /// The sender will get no answer to `ask` (C70, C104), so it stops waiting.
    private mutating func volumeUnanswered(_ id: String, _ ask: UInt64) {
        guard ask != 0, let index = unanswered.firstIndex(where: { $0.ask == ask }) else { return }
        unanswered.remove(at: index)
        if unanswered.isEmpty, let requested, requested.id == id {
            levels[id] = requested.level
            self.requested = nil
        }
    }

    /// A status's volume (C70, C104, C105): the answer to a level sent keeps
    /// the own level and any other level moves it by the zone, or is held for
    /// the row at zone 0 (S415), except the session's first when it is louder,
    /// which is set to zone × own level instead.
    private mutating func volumeReported(_ id: String, _ volume: CastVolume, answersMute: Bool) -> CastOutcome? {
        let shown = ownLevel(of: id)
        let zone = self.zone(of: id)
        let level = volume.level
        let opening = attempt?.heardVolume == false
        attempt?.heardVolume = true
        let handed = asc_cast_zone_level(zone, shown ?? 0)
        // Below the level its start was handed, the device was turned down before it played, or has yet to take
        // that level (C105).
        let quieter = opening && !volume.fixed && shown != nil && level < handed
            && !asc_cast_volume_answers(handed, level, volume.step)
        let first = opening && !quieter
        let answered = unanswered.firstIndex { asc_cast_volume_answers($0.level, level, volume.step) }
        let answeredSent = answered.map { unanswered[$0].level }
        if let answered { unanswered.removeFirst(answered + 1) }
        // The answer to a mute repeating the known level is no change from elsewhere: a level still awaited stays.
        let elsewhere = answered == nil && (quieter || !(answersMute && volumes[id]?.level == level))
        let own: Double
        if first {
            own = asc_cast_zone_start_own_level(zone, shown != nil, shown ?? 0, level)
        } else if !elsewhere {
            // A change from elsewhere took the slider's request: an answer after it is the level the device now plays.
            if let sent = answeredSent, outrun == id {
                own = asc_cast_zone_own_level(sent, zone, shown ?? sent)
            } else {
                own = shown ?? asc_cast_zone_own_level(level, zone, level)
            }
        } else {
            own = asc_cast_zone_own_level(level, zone, shown ?? level)
            if zone == 0 { held = (id, level) }
        }
        if requested?.id == id, elsewhere || unanswered.isEmpty {
            requested = nil
        }
        if elsewhere, !unanswered.isEmpty { outrun = id }
        if unanswered.isEmpty, outrun == id { outrun = nil }
        levels[id] = own
        let changed = volumes[id] != volume || ownLevel(of: id) != shown
        volumes[id] = volume
        if first, !asc_cast_volume_answers(asc_cast_zone_level(zone, own), level, volume.step),
           let send = levelToSend(id, own: own) {
            return .setVolume(send)
        }
        return changed ? .changed : nil
    }

    /// The step a device that reports none moves by, as a level.
    static let fallbackVolumeStep = 0.05

    /// An arrow key on the device's slider: one of its own steps once its
    /// status gave one, else the fallback step. Either way the slider, and
    /// what VoiceOver reads back, shows the level the step should reach from
    /// the level shown until the device's status answers. Nil when no session
    /// runs for it or its volume is fixed.
    mutating func stepVolume(_ id: String, up: Bool) -> CastVolumeStep? {
        guard isLive(id), volumes[id]?.fixed != true else { return nil }
        let reported = volumes[id]?.step ?? 0
        let deviceStep = reported > 0 && reported <= 1 ? reported : 0
        let size = deviceStep > 0 ? deviceStep : Self.fallbackVolumeStep
        // A step moves the row (S415); at zone 0 it sends nothing.
        var own = 0.0
        // Unrounded, 0.4 + 0.02 lands past 0.42, and a status of 0.43, exactly
        // half a step away, would answer the level sent (C70).
        let row = ((deviceLevel(of: id) + (up ? size : -size)) * 1e8).rounded() / 1e6
        guard asc_cast_row_move(row, zone(of: id), &own)
        else { return nil }
        requested = (id, own)
        outrun = nil
        attempt?.reportedMute = nil
        // The device's own step moves its level, which is the own level only at zone 1 (C104).
        // The sender's own step has an ask the model never learns, so its level
        // isn't awaited; a drag level the step replaces is reported under its own ask.
        if deviceStep > 0, zone(of: id) == 1 { return .device(up: up) }
        return levelToSend(id, own: own).map { .level($0) }
    }

    /// The user's offset for `id`, as the field takes it; nil when unchanged
    /// or not a number.
    mutating func setOffset(_ id: String, ms: Double) -> Double? {
        let stored: Double? = offsets[id] ?? (memoryUnread ? nil : 0)
        guard let clamped = Self.clampedOffset(ms), stored != clamped else { return nil }
        offsets[id] = clamped > 0 ? clamped : nil
        offsetsWritten.insert(id)
        return clamped
    }

    /// Forgets the offset of `id`, so its next calibration searches the
    /// longest window again; false when none was stored.
    mutating func clearOffset(_ id: String) -> Bool {
        guard offsets.removeValue(forKey: id) != nil else { return false }
        offsetsWritten.insert(id)
        return true
    }

    /// An offset in whole ms, clamped to 0 to 20 000; nil when it isn't finite.
    static func clampedOffset(_ ms: Double) -> Double? {
        guard ms.isFinite else { return nil }
        return min(maxOffsetMs, max(0, ms.rounded()))
    }

    /// The name `id` is listed under: the one it announces, else the
    /// address it was added with; empty once it left the list.
    func listedName(_ id: String) -> String {
        let announced = devices[id]?.name ?? ""
        return announced.isEmpty ? manualAddresses[id]?.text ?? "" : announced
    }

    private mutating func rememberNames(_ dropped: [String: CastDevice]) {
        for (id, device) in dropped where !device.name.isEmpty { goneNames[id] = device.name }
    }

    /// The name zone member `id` is listed under: its own, else the address
    /// it was added with, but only while its zone kept no name for it (S286).
    func zoneListedName(_ id: String, kept: String?) -> String {
        let announced = devices[id]?.name ?? ""
        let own = announced.isEmpty ? goneNames[id] ?? "" : announced
        return own.isEmpty && kept == nil ? manualAddresses[id]?.text ?? "" : own
    }

    /// The device that is on and its listed name, read before an event that
    /// may empty the list (a stopped search or sender) so its notice can name it.
    var listedOn: [String: String] {
        enabled.map { [$0: listedName($0)] } ?? leftOn.map { [$0.device.id: $0.device.name] } ?? [:]
    }

    /// The device that is on counts for local outputs while it is in a
    /// session or listed online.
    var chosen: Bool {
        guard let id = enabled else { return false }
        return attempt?.device == id || starting == id || devices[id].map { !$0.offline } == true
    }

    /// How long local outputs wait for the device that is on: its offset;
    /// nil while none is chosen.
    var anchorMs: Double? {
        guard chosen, let id = enabled else { return nil }
        return offset(of: id)
    }

    /// What local outputs wait for: L while an AirPlay speaker is chosen,
    /// the Cast offset while a Cast speaker is, the longer when both are.
    static func networkWaitMs(airPlay: Double?, cast: Double?) -> Double? {
        switch (airPlay, cast) {
        case let (a?, c?): return max(a, c)
        case let (a, c): return a ?? c
        }
    }

    func listState(now: Date) -> CastListState {
        switch discovery {
        case .off: return .quiet
        case .failed: return devices.isEmpty ? .failed : .quiet
        case .browsing(let since):
            if !devices.isEmpty { return .quiet }
            return now.timeIntervalSince(since) >= Self.noneFoundAfter ? .noneFound : .searching
        }
    }
}

/// With an AirPlay speaker and a Cast device both chosen, the one with the
/// shorter latency waits for the other (C77). AirPlay speakers wait for a
/// longer Cast offset as far as the sender's delay limit reaches, and play
/// ahead of the device by the rest (P99); the Cast feed waits for a longer L.
enum NetworkHoldBack {
    /// The AirPlay sender's largest delay per speaker, in ms.
    static let airPlayLimitMs = Double(ASC_AIRPLAY_MAX_DELAY_MS)

    /// How much later than L the AirPlay speakers should play: the Cast
    /// offset's lead over L, else 0. `airPlay` is L, nil while no AirPlay
    /// speaker is chosen; `cast` the offset, nil while no device is.
    static func airPlayMs(airPlay: Double?, cast: Double?) -> Double {
        guard let airPlay, let cast, airPlay.isFinite, cast.isFinite else { return 0 }
        return max(0, cast - airPlay)
    }

    /// How long the Cast feed waits: L's lead over the Cast offset, else 0.
    static func castMs(airPlay: Double?, cast: Double?) -> Double {
        guard let airPlay, let cast, airPlay.isFinite, cast.isFinite else { return 0 }
        return max(0, airPlay - cast)
    }

    /// The part of the AirPlay hold-back `wantedMs` the sender plays.
    static func airPlayAppliedMs(_ wantedMs: Double) -> Double { min(max(0, wantedMs), airPlayLimitMs) }

    /// How far ahead of the Cast device the AirPlay speaker furthest past
    /// the limit plays: the sender caps hold-back plus its offset E - e_s (S283).
    static func airPlayAheadMs(_ wantedMs: Double, offsetsMs: [Double]) -> Double {
        offsetsMs.map { wantedMs + $0 - airPlayLimitMs }.reduce(0, max)
    }

    /// What the host hands the AirPlay sender, the Cast feed and the local
    /// outputs for one state of the speakers (C77, C101, S244).
    struct Targets {
        /// L while an AirPlay speaker is chosen and listed, else nil.
        let airPlay: Double?
        /// The offset of the Cast device or group that is on, else nil.
        let cast: Double?

        init(airPlayChosen: Bool, latencyMs: Double, cast: CastModel) {
            airPlay = airPlayChosen ? latencyMs : nil
            self.cast = cast.anchorMs
        }

        /// What the network speakers play at, nil while none is chosen.
        var waitMs: Double? { CastModel.networkWaitMs(airPlay: airPlay, cast: cast) }
        var airPlayMs: Double { NetworkHoldBack.airPlayMs(airPlay: airPlay, cast: cast) }
        var castMs: Double { NetworkHoldBack.castMs(airPlay: airPlay, cast: cast) }

        /// The local outputs wait for `waitMs` while a network speaker is
        /// chosen, whichever kind (the core reads the latency only then).
        func localHoldBacks(takingPart uids: [String], reference: String?, offsets: [String: Double]) -> [String: Double] {
            let wait = waitMs
            return LocalDelay.holdBacks(takingPart: uids, reference: reference, offsets: offsets,
                                        airPlayChosen: wait != nil, latencyMs: wait ?? 0)
        }
    }
}

/// The notice that the AirPlay speakers play ahead of the Cast device that
/// is on: posted while the delay limit leaves them 50 ms or more ahead,
/// cleared once they keep up. A dismissed one comes back only when the
/// device or the amount, in tenths of a second, changes.
struct AirPlayAheadNotice: Equatable {
    /// Less than this ahead is within the sync tolerance.
    static let thresholdMs = 50.0

    struct Shown: Equatable {
        var device: String
        var tenths: Int
    }

    /// What to do with the notices: drop the one about `clear`, post `post`.
    struct Step: Equatable {
        var clear: String?
        var post: Shown?
    }

    private(set) var shown: Shown?

    /// `device`: the Cast device that is on, if any. Nil when nothing changes.
    mutating func update(device: String?, aheadMs: Double) -> Step? {
        var now: Shown?
        if let device, aheadMs.isFinite, aheadMs >= Self.thresholdMs {
            now = Shown(device: device, tenths: max(1, Int((aheadMs / 100).rounded())))
        }
        guard now != shown else { return nil }
        let step = Step(clear: shown?.device, post: now)
        shown = now
        return step
    }
}

/// The device memory between runs: the core's JSON (per device, the format
/// that last worked and the offset), in AudioSync's Application Support
/// folder. It holds no secrets, so unlike the pairings it stays in backups.
enum CastMemoryFile {
    static let fileName = "cast-devices.json"

    static func file(in applicationSupport: URL) -> URL {
        applicationSupport.appendingPathComponent("AudioSync", isDirectory: true)
            .appendingPathComponent(fileName)
    }

    /// Writes through a temporary file, so a crash mid-write leaves the
    /// previous memory whole.
    static func save(_ json: String, to url: URL) throws {
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(json.utf8).write(to: url, options: .atomic)
    }

    /// Whether the core reads `data` as device memory: UTF-8 text holding a
    /// JSON object that no newer format version wrote. Entries it can't use
    /// are skipped by the core alone.
    static func reads(_ data: Data) -> Bool {
        // The core's JSON reader refuses a byte order mark, which Foundation's skips.
        guard !data.starts(with: [0xEF, 0xBB, 0xBF]), let text = String(data: data, encoding: .utf8) else { return false }
        return asc_cast_memory_reads(text)
    }

    /// Copies `bytes` next to the file at `url` as
    /// `cast-devices.ignored-<seconds since 1970>.json`, owner-only, with
    /// `-2`, `-3` and so on after the time when that name is taken.
    static func keepAside(_ bytes: Data, next url: URL, now: Date = Date()) throws -> URL {
        let seconds = max(0, Int(now.timeIntervalSince1970))
        let stem = url.deletingPathExtension().lastPathComponent
        for number in 1...100 {
            let suffix = number == 1 ? "" : "-\(number)"
            let copy = url.deletingLastPathComponent().appendingPathComponent("\(stem).ignored-\(seconds)\(suffix).json")
            let fd = open(copy.path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0o600)
            if fd < 0 {
                if errno == EEXIST { continue }
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
            let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: false)
            do {
                try handle.write(contentsOf: bytes)
                try handle.close()
            } catch {
                try? handle.close()
                unlink(copy.path)
                throw error
            }
            return copy
        }
        throw POSIXError(.EEXIST)
    }
}

/// The device memory file over one run: what launch read for the core, and
/// a file that didn't read kept aside before the first save replaces it.
struct CastMemoryStore {
    enum Problem: Error {
        /// The file is there but couldn't be read, so it isn't replaced.
        case unreadable(Error)
    }

    /// Why a save failed, for the debug log, by domain and code: a file error's
    /// own text gives the path, and the home folder in it names the account.
    static func whyUnsaved(_ error: Error) -> String {
        if case Problem.unreadable(let cause) = error { return "it can't be read, " + whyUnsaved(cause) }
        let failure = error as NSError
        let cause = failure.userInfo[NSUnderlyingErrorKey] as? NSError
        return "\(failure.domain) \(failure.code)" + (cause.map { " (\($0.domain) \($0.code))" } ?? "")
    }

    let url: URL
    /// The text for the core; nil when there is no file or it isn't text.
    let json: String?
    private var pending: Pending
    /// A save merged the file unread at launch into the sender's memory.
    private(set) var merged = false
    var unread: Bool {
        if case .recheck = pending { return true }
        return false
    }

    private enum Pending {
        case none
        /// Bytes read at launch that the core doesn't read.
        case keep(Data)
        /// Launch couldn't read the file; the next save tries again.
        case recheck
    }

    init(url: URL) {
        self.url = url
        switch Self.read(url) {
        case .success(let data?):
            json = String(data: data, encoding: .utf8)
            pending = CastMemoryFile.reads(data) ? .none : .keep(data)
        case .success(nil):
            json = nil
            pending = .none
        case .failure:
            json = nil
            pending = .recheck
        }
    }

    /// Writes `json` over the file; returns the copy kept aside, which only
    /// the first save of a run whose file didn't read makes. A file unread at
    /// launch that reads now is merged into `sender`'s memory first, which
    /// is then written instead.
    mutating func save(_ json: String, filling sender: OpaquePointer? = nil) throws -> URL? {
        var json = json
        if case .recheck = pending {
            switch Self.read(url) {
            case .success(let data?) where CastMemoryFile.reads(data):
                pending = .none
                if let sender, let text = String(data: data, encoding: .utf8), asc_cast_fill_memory(sender, text),
                   let raw = asc_cast_memory_json(sender) {
                    json = String(cString: raw)
                    merged = true
                }
            case .success(let data?): pending = .keep(data)
            case .success(nil): pending = .none
            case .failure(let error): throw Problem.unreadable(error)
            }
        }
        var kept: URL?
        if case .keep(let bytes) = pending {
            kept = try CastMemoryFile.keepAside(bytes, next: url)
            pending = .none
        }
        try CastMemoryFile.save(json, to: url)
        return kept
    }

    /// The file's bytes, nil when there is none.
    private static func read(_ url: URL) -> Result<Data?, Error> {
        do {
            return .success(try Data(contentsOf: url))
        } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
            return .success(nil)
        } catch {
            return .failure(error)
        }
    }
}

/// A Google Cast device the user adds by address when multicast DNS is
/// blocked (C18): an IPv4 address or a host name, and a port, 8009 when
/// none is typed. A host name is looked up when the device is added, and
/// again by the sender at every new connection.
struct CastManualAddress: Hashable {
    static let defaultPort: UInt16 = 8009

    /// Lowercased, without a trailing dot.
    let host: String
    let port: UInt16

    /// What the list stores and a row shows: the host, with `:port` only
    /// for a port other than 8009.
    var text: String { port == Self.defaultPort ? host : "\(host):\(port)" }
    var isIPv4: Bool { Self.isIPv4(host) }

    /// Reads what the user typed; nil unless it is a host name or an IPv4
    /// address, with an optional port from 1 to 65535.
    init?(_ typed: String) {
        var host = Substring(typed.trimmingCharacters(in: .whitespacesAndNewlines))
        var port = Self.defaultPort
        if let colon = host.lastIndex(of: ":") {
            let number = host[host.index(after: colon)...]
            guard (1...5).contains(number.count), number.allSatisfy(\.isASCIIDigit),
                  let value = UInt16(number), value > 0 else { return nil }
            port = value
            host = host[..<colon]
        }
        if host.hasSuffix(".") { host = host.dropLast() }
        let lowered = host.lowercased()
        let numeric = lowered.allSatisfy { $0 == "." || $0.isASCIIDigit }
        guard numeric ? Self.isIPv4(lowered) : Self.isHostName(lowered) else { return nil }
        self.host = lowered
        self.port = port
    }

    /// Four decimal parts from 0 to 255, without leading zeros, which the
    /// core would not read; 0.0.0.0, broadcast and multicast name no device.
    static func isIPv4(_ text: String) -> Bool {
        let parts = text.split(separator: ".", omittingEmptySubsequences: false)
        let wellFormed = parts.count == 4 && parts.allSatisfy { part in
            (1...3).contains(part.count) && part.allSatisfy(\.isASCIIDigit)
                && (part.count == 1 || part.first != "0") && Int(part).map { $0 <= 255 } == true
        }
        return wellFormed && text != "0.0.0.0" && text != "255.255.255.255"
            && Int(parts[0]).map { !(224...239).contains($0) } == true
    }

    /// Labels of letters, digits and hyphens (RFC 1123), 63 characters at
    /// most and not starting or ending with a hyphen, 253 in all; a last
    /// label of only digits is a malformed IPv4 address, not a name.
    static func isHostName(_ text: String) -> Bool {
        let labels = text.split(separator: ".", omittingEmptySubsequences: false)
        guard (1...253).contains(text.count), labels.last?.allSatisfy(\.isASCIIDigit) == false else { return false }
        return labels.allSatisfy { label in
            (1...63).contains(label.count) && label.first != "-" && label.last != "-"
                && label.allSatisfy { $0 == "-" || $0.isASCIIDigit || ("a"..."z").contains($0) }
        }
    }
}

/// Why the address sheet stays open.
enum CastAddProblem: Equatable {
    /// Not a host name or IPv4 address with an optional port.
    case unreadable
    /// A name that doesn't resolve, an address where nothing answers, or a
    /// sender that is gone.
    case notFound
}

/// The addresses the user added, in the order added, one entry each; the
/// app adds them to the sender again at every launch.
struct CastManualList: Equatable {
    static let maxAddresses = 64

    private(set) var addresses: [CastManualAddress] = []

    /// From the stored strings; one that no longer reads, or repeats, is
    /// dropped, and only the first `maxAddresses` are kept.
    init(stored: Any?) {
        for text in (stored as? [Any] ?? []).compactMap({ $0 as? String }) {
            if let address = CastManualAddress(text) { add(address) }
        }
    }

    var stored: [String] { addresses.map(\.text) }

    /// False when it is listed already or the list is full.
    @discardableResult
    mutating func add(_ address: CastManualAddress) -> Bool {
        guard !addresses.contains(address), addresses.count < Self.maxAddresses else { return false }
        addresses.append(address)
        return true
    }

    @discardableResult
    mutating func remove(_ address: CastManualAddress) -> Bool {
        guard let index = addresses.firstIndex(of: address) else { return false }
        addresses.remove(at: index)
        return true
    }
}

extension SettingsStore {
    var castManualList: CastManualList { CastManualList(stored: read(Keys.castManualAddresses)) }

    var castFoundIDs: [String: String] {
        (read(Keys.castFoundIDs) as? [String: Any])?.compactMapValues { $0 as? String } ?? [:]
    }

    func save(_ list: CastManualList) {
        write(list.addresses.isEmpty ? nil : list.stored, Keys.castManualAddresses)
    }
}

private extension Character {
    var isASCIIDigit: Bool { ("0"..."9").contains(self) }
}
