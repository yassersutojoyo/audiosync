import CAudioSyncCore
import CoreAudio
import Foundation

/// What a stop leaves for the next start (S506), saved as JSON.
struct MasterMemory: Codable, Equatable {
    struct Last: Codable, Equatable {
        var kDb: Double
        var anchorDb: Double
        /// The other speakers' gain at the last position above 0; nil while none is known.
        var gainDb: Double?
        var position: Double
        var silent: Bool
        /// The default output's UID; nil when the Mac had none.
        var output: String?
        /// That output's data source, which the headphone jack can change while the UID stays.
        var source: UInt32?
        /// The master was that output's volume, not AudioSync's own.
        var systemVolume: Bool
        /// `position` is what a fold wrote; the output may have rounded it since.
        var isUnread: Bool?
        /// The dB K was counted on (S521); nil for an output with one dB reading.
        var basis: String?
    }

    /// nil before the first start that keeps one.
    var last: Last?
    /// The outputs the fold ran for, by UID.
    var folded: Set<String> = []
    /// A fresh install that has never streamed (S503).
    var fresh = false
    var noticeShown = false
    /// The level unmuting at 0 brings back, 0 to 100, by output and data source.
    var heard: [String: Double] = [:]
    var lastHeard: Double?
    /// The channels' volumes the user last had, by output and data source, on one with a volume per channel.
    var balances: [String: [Double]] = [:]
    /// The folds whose volume the Mac may still lose, by output and data source (S545); optional, since a version
    /// without them stored none.
    var folds: [String: FoldRecord]?
}

/// One fold of an output, kept until a later boot shows that the Mac has its volume (S545).
struct FoldRecord: Codable, Equatable {
    let uid: String
    /// The core's record byte for byte, so a field the core adds at its end needs no line here.
    private var bytes: Data
    /// Where the user had moved the volume to and the output didn't show it yet, and where the fold's own write is with
    /// only some channels through, 0 to 1.
    let moves: [Double]
    /// The dB its levels are counted on, as `MasterMemory.Last` has it (S521).
    var basis: String?
    /// The boot its last level was seen in; nil while none is known.
    var boot: MacBoot?

    init(uid: String, _ record: AscMasterRecord, moves: [Double], basis: String?) {
        (self.uid, self.moves, self.basis) = (uid, moves, basis)
        bytes = withUnsafeBytes(of: record) { Data($0) }
    }

    var record: AscMasterRecord {
        get {
            var record = AscMasterRecord()
            withUnsafeMutableBytes(of: &record) { $0.copyBytes(from: bytes.prefix($0.count)) }
            return record
        }
        set { bytes = withUnsafeBytes(of: newValue) { Data($0) } }
    }
}

/// One run of the Mac, from a start to the next (S545).
struct MacBoot: Codable, Equatable {
    /// When it began by the clock, in seconds.
    var started: Double
    /// Nanoseconds of a clock that only grows until the Mac restarts, also while it sleeps.
    var running: UInt64

    /// nil where the Mac doesn't say.
    static func now() -> MacBoot? {
        var started = timeval()
        var size = MemoryLayout<timeval>.size
        guard sysctlbyname("kern.boottime", &started, &size, nil, 0) == 0, started.tv_sec > 0 else { return nil }
        return MacBoot(started: Double(started.tv_sec) + Double(started.tv_usec) / 1e6,
                        running: clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW))
    }

    /// `now` as an ASC_MASTER_BOOT_ code against `seen`, the one a level was seen in.
    static func code(_ now: MacBoot?, since seen: MacBoot?) -> UInt32 {
        guard let now, let seen else { return UInt32(ASC_MASTER_BOOT_UNKNOWN) }
        if now.running < seen.running { return UInt32(ASC_MASTER_BOOT_LATER) }
        return UInt32(abs(now.started - seen.started) < 5 ? ASC_MASTER_BOOT_SAME : ASC_MASTER_BOOT_UNKNOWN)
    }
}

/// Why every other speaker is silent, the first that applies: the default
/// output is muted, it is at 0, or they wait for the user's next move.
enum MasterSilence: Equatable { case muted, atZero, held }

/// The line under the master volume while nothing is silent.
enum MasterLine: Equatable {
    /// The master is the macOS volume of this output.
    case systemVolume(of: String)
    /// The default output has no macOS volume, so the master is AudioSync's own.
    case own(output: String)

    /// The output whose volume the master is.
    var driven: String? {
        guard case .systemVolume(let name) = self else { return nil }
        return name
    }
}

/// What a speaker's row says about the master; none while AudioSync's own counts.
enum MasterRowNote: Equatable {
    /// The master is this output's own volume.
    case isMaster
    case silent(MasterSilence)
    /// It plays this many whole dB under its row's number.
    case follows(Int)
    case atItsNumber

    static func of(isMasterOutput: Bool, state: SpeakerState, silence: MasterSilence?, underDb: Int?) -> MasterRowNote? {
        if isMasterOutput { return state == .off ? nil : .isMaster }
        guard state == .playing else { return nil }
        if let silence { return .silent(silence) }
        return underDb.map { $0 > 0 ? .follows($0) : .atItsNumber }
    }
}

/// The speakers whose row a later switch-on keeps, by speaker key (S503).
struct MetSpeakers: Equatable {
    /// nil on an install updated from before they were kept: nothing there tells a new speaker from
    /// one that played at the default 60, so none counts as new (S515).
    private(set) var keys: Set<String>?

    init(stored: Set<String>?, fresh: Bool) {
        keys = stored ?? (fresh ? [] : nil)
    }

    /// Whether `key` is new, as it is about to play; `hasRow`: its level is stored.
    mutating func switchedOn(_ key: String, hasRow: Bool) -> Bool {
        keys?.insert(key).inserted == true && !hasRow
    }

    mutating func moved(_ old: String, to new: String) {
        if keys?.contains(old) == true { keys?.insert(new) }
    }
}

/// The one-time notice of S507.
enum MasterNotice: Equatable {
    /// The Mac's volume went down to what the master reads `now`; it read `before`.
    case lower(now: Double, before: Double)
    case muted, atZero
}

/// The default output's volume in dB, beside what `DeviceVolumeAccess` reads.
protocol SystemVolumeAccess: DeviceVolumeAccess {
    func readDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double?
    func dataSource(_ device: AudioDeviceID) -> UInt32?
    /// The dB of slider position `scalar`; sets nothing.
    func db(at scalar: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double?
    /// The slider position of `db`, which some Macs count on another curve than `db(at:)` (S521).
    func position(of db: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double?
    func dbRange(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> ClosedRange<Double>?
    func kind(_ device: AudioDeviceID) -> (transport: UInt32?, terminal: UInt32?)
    var model: String { get }
    var macOS: OperatingSystemVersion { get }
    func sha256(ofFile path: String) -> String?
}

/// The master as the default output's own volume (S493 to S507). The core
/// decides; this reads, listens and writes. An output without a settable
/// volume in dB leaves the master to AudioSync's own (S505). Main thread.
final class SystemMaster {
    struct Output: Equatable {
        let uid: String
        let device: AudioDeviceID
        /// macOS's name for it.
        var name = ""
        /// macOS keeps a volume for each data source, so each is an output of its own here.
        var source: UInt32?

        var key: String { source.map { "\(uid)/\($0)" } ?? uid }

        func isSame(as other: Output?) -> Bool { uid == other?.uid && source == other?.source }
    }

    struct Reading: Equatable {
        /// The slider, 0 to 1, the mute left out.
        var position: Double
        var db: Double
        var muted: Bool
        /// Each volume control's own position, in `controls.volume`'s order.
        var levels: [Double]

        fileprivate var level: AscMasterLevel { AscMasterLevel(position: position, db: db) }
        fileprivate var isSilent: Bool { muted || position <= 0 }
    }

    /// A lower volume written for an arrival. Core Audio may apply it after
    /// the call returns, so a reading counts only once it got there.
    private struct Fold {
        let id: Int
        let output: Output
        var arrival: AscMasterArrival
        let asked: AscMasterWrite
        /// What was written to each volume control.
        let wanted: [Double]
        let found: Reading
        /// The output's level right before the write.
        let over: AscMasterLevel
        /// An earlier run asked for it first, and its record has the gain of the wait (S545).
        let isAgain: Bool
        let last: MasterMemory.Last?
        let noticeShown: Bool
        /// The master position every speaker plays with until then.
        let before: Double
        let curve: SpeakerCurve?
        let basis: String?
        /// What its output's row became before the output showed the write, and for which level.
        var given: (row: Double, level: AscMasterLevel)?

        /// The output's row from before the fold for each 1 of the one it has now, before it shows the volume asked for.
        /// Only the fold's own row is rounded, down, so this goes by the dB and a preset's row is no louder either.
        var rowBefore: Double {
            guard let given, given.row > 0 else { return 1 }
            guard before > 0 else { return (arrival.has_row ? arrival.row : 100) / given.row }
            return pow(10, (given.level.db - found.db - asc_master_position_db(before)) / 60)
        }

        /// Every channel is where it was written to, or at the nearest step of an output with whole steps;
        /// `orFound`: or still where it was.
        func isShown(_ now: Reading, orFound: Bool = false) -> Bool {
            let slack = asked.to_zero ? 1e-4 : SystemMaster.halfStep
            return now.levels.count == wanted.count && zip(now.levels, zip(wanted, found.levels)).allSatisfy {
                let off = abs($0 - $1.0)
                return (orFound && $0 == $1.1) || (off < slack && (off < abs($0 - $1.1) || $1.1 <= 0))
            }
        }

        /// What the output shows once the write is through.
        var target: Reading {
            let position = wanted.reduce(0, +) / Double(max(1, wanted.count))
            return Reading(position: position, db: asked.to_zero ? -.infinity : curve?.db(at: position) ?? asked.level_db,
                           muted: found.muted, levels: wanted)
        }
    }

    /// What the app keeps and this asks for.
    struct Host {
        /// An output's own row, 0 to 100; nil when it was never heard through one.
        var row: (String) -> Double? = { _ in nil }
        var setRow: (String, Double) -> Void = { _, _ in }
        /// An output was folded: its row in each preset goes through the first too, or through the second when it was
        /// set since the fold (S516).
        var foldPresets: (String, (Double) -> Double, (Double) -> Double) -> Void = { _, _, _ in }
        /// No gain of the others is known above volume 0, so the presets give up the whole of their own master (S516).
        var foldPresetsWhole: () -> Void = {}
        /// AudioSync's own master, 0 to 100.
        var inAppMaster: () -> Double = { 100 }
        var setInAppMaster: (Double) -> Void = { _ in }
        /// The level unmuting AudioSync's own master goes to.
        var setInAppUnmute: (Double) -> Void = { _ in }
        /// AudioSync's own master as the settings have it.
        var savedMaster: () -> Double = { 100 }
        var save: (MasterMemory) -> Void = { _ in }
        /// The save before a fold's write: true once the system has it (S545).
        var saveFirst: (MasterMemory) -> Bool = { _ in true }
        /// Runs the end of a fold and saves all it changes at once (S545).
        var keepFold: (() -> Void) -> Void = { $0() }
        /// A gain, the master or the model may have changed.
        var changed: () -> Void = {}
        var notice: (MasterNotice) -> Void = { _ in }
    }

    private(set) var memory: MasterMemory
    private(set) var output: Output?
    /// nil while the default output has no volume to be the master.
    private(set) var reading: Reading? {
        didSet {
            // A drag down to 0 passes every level, so only 5 or above counts (S429), and nobody hears the level
            // a fold to 0 leaves.
            if let reading, fold?.asked.to_zero != true, asc_master_unmute_keeps(reading.position * 100, false) {
                heard(reading.position * 100)
            }
            if let reading, let from = turnedFrom, from.position <= 0 { turnedFrom = reading.level }
        }
    }
    /// Another one each time AudioSync itself puts the master on another number: a slider held since then says
    /// nothing about the new one (S502).
    private(set) var epoch = 0
    /// A session plays.
    private(set) var streaming = false
    /// The session silences the default output's own sound; until it does, no fold is written (S502).
    private var silencing = false
    /// The fold that waits for that; until then every speaker keeps the gain it had, less what the Mac is turned down by.
    private var waiting: Fold?
    /// The volume that counts from: the output's as the first speaker was switched on, or the first one above 0 since.
    private var turnedFrom: AscMasterLevel?

    private let access: SystemVolumeAccess
    private let host: Host
    private let schedule: (@escaping () -> Void) -> Void
    private let after: (Double, @escaping () -> Void) -> Void
    private let boot: () -> MacBoot?
    private let log: (() -> String) -> Void
    /// What was kept before a volume change, and the volume then or since. The
    /// headphone jack changes the source and the volume in either order.
    private struct Swap {
        let id: Int
        var last: MasterMemory.Last?
        /// The position before that change.
        let from: Double
        let first: [Double]
        var levels: [Double]
        /// The balance and the waiting fold of the output then, which the change may have touched.
        let balance: [Double]?
        let left: Fold?
        /// It may as well be the user's own move that arrived.
        var mayBeOwn = false
        /// A fold was waiting, so nothing was taken from it.
        var inFold = false

        /// `now` may be more of one jack change: its channels can come one by
        /// one, each of them once.
        func takesIn(_ now: [Double]) -> Bool {
            now.count == levels.count && now.indices.allSatisfy { now[$0] == levels[$0] || levels[$0] == first[$0] }
        }
    }
    /// The volume changed, and the data source's own change may still follow.
    private var beforeSwap: Swap?
    /// The data source changed, and its volume may still follow.
    private var afterSwap: Swap?
    private var swaps = 0
    /// The mute or the volume at 0 ended, or the data source changed, within `settleTime`: the
    /// jack's two sources may each have a mute and a volume of their own.
    private var recent: [Recent: Int] = [:]
    private enum Recent { case unmute, jack }
    /// The position the latest silence ended at.
    private var silentAt = 0.0
    /// How long Core Audio may take, in seconds, to report one change after another.
    private static let settleTime = 0.5
    /// How long a write may take to show; one that shows later counts as the user's.
    private static let lateTime = 3.0
    /// How long a fold may take to show, as on Windows and Linux (S502).
    private static let lateFold = 5.0
    /// Half of a sixteenth, the coarsest step an output rounds to.
    private static let halfStep = 0.032
    private var controls = DeviceVolumeControls()
    /// Each checked curve with the check this Mac fails, read once as macOS and its files don't change meanwhile.
    private let curves: [(curve: SpeakerCurve, mismatch: String?)]
    /// The output's dB property and its conversion from a position disagree (S521).
    private var hasTwoReadings = false
    /// What counts as its dB then; nil without a checked one.
    private var curve: SpeakerCurve?
    /// The outputs AudioSync wrote a volume to within `lateTime`, each with its last write.
    private var written: [String: Int] = [:]
    /// What those were, the oldest first, until the output shows them, each with the volume it was moved from.
    private var sent: [String: [(from: [Double], to: [Double])]] = [:]
    /// What had been written before an output's fold and not shown: it may still show and counts for nothing (S502).
    private var older: [String: (fold: Int, levels: [[Double]])] = [:]
    /// What the output really shows while that is one of those.
    private var passed: Reading?
    /// The fold whose lower volume the output hasn't shown yet.
    private var fold: Fold?
    /// Those left waiting by a change of the default output, by output.
    private var leftFolds: [String: Fold] = [:]
    /// The folds the settings don't have yet but for their records, by output (S545).
    private var unsaved: [String: Fold] = [:]
    /// The outputs whose record waits for the level they show, that level until it has stood for `settleTime`, and the
    /// first one this launch read (S545).
    private var undecided: Set<String> = []
    private var looks: [String: (level: AscMasterLevel, id: Int)] = [:]
    private var looked = 0
    private var firsts: [String: AscMasterLevel] = [:]
    /// Those of them the default output changed to: the others kept their gain there, whatever becomes of the record.
    private var anchored: Set<String> = []
    /// Those whose lost 0 was asked for again (S545).
    private var asksZero: Set<String> = []
    /// The position the user set, 0 to 1, until the output shows it.
    private var asked: Double? { didSet { askedShown = false } }
    /// The output has been at `asked`, give or take its steps.
    private var askedShown = false
    private var writes = 0
    private var writing = false
    private var folds = 0
    private var offset: AscMasterOffset
    private var held: Bool

    init(memory: MasterMemory, access: SystemVolumeAccess, host: Host,
         schedule: @escaping (@escaping () -> Void) -> Void = { DispatchQueue.main.async(execute: $0) },
         after: @escaping (Double, @escaping () -> Void) -> Void = {
             DispatchQueue.main.asyncAfter(deadline: .now() + $0, execute: $1)
         },
         boot: @escaping () -> MacBoot? = MacBoot.now,
         log: @escaping (() -> String) -> Void = { DebugTrace.log($0()) }) {
        self.memory = memory
        self.access = access
        self.host = host
        self.schedule = schedule
        self.after = after
        self.boot = boot
        self.log = log
        curves = SpeakerCurve.verified.map { ($0, $0.mismatch(on: access)) }
        offset = AscMasterOffset(k_db: memory.last?.kDb ?? 0, anchor_db: memory.last?.anchorDb ?? 0)
        held = memory.last?.silent ?? false
        for (key, kept) in memory.folds ?? [:] {
            let counts = asc_master_record_counts(kept.record, host.row(kept.uid) ?? 0, host.savedMaster(),
                                                  memory.folded.contains(kept.uid))
            if counts { undecided.insert(key) } else { self.memory.folds?[key] = nil }
        }
    }

    // MARK: What the app shows and plays

    var model: UInt32 { asc_master_model(reading != nil, false) }
    var isSystemVolume: Bool { model == UInt32(ASC_MASTER_SYSTEM_VOLUME) }

    /// The master, 0 to 100, as the slider shows it: muted, it keeps its place.
    var shown: Double { reading.map { (asked ?? $0.position) * 100 } ?? host.inAppMaster() }

    /// nil while the others play, and where the master is AudioSync's own.
    var silence: MasterSilence? {
        guard let reading else { return nil }
        return reading.muted ? .muted : reading.position <= 0 ? .atZero : streaming && held ? .held : nil
    }

    /// The default output's UID while its volume is the master.
    var systemOutputUID: String? { reading == nil ? nil : output?.uid }

    /// The master position, 0 to 100, whose gain local output `uid` plays
    /// with; nil for every AirPlay and Cast speaker.
    func position(for uid: String?) -> Double {
        let isDefault = uid != nil && uid == output?.uid
        // Its own sound still plays there, and both together are up to 6 dB louder.
        if isDefault, streaming, !silencing { return 0 }
        let position = sharedPosition(isDefault)
        guard !isDefault, let uid else { return position }
        // One left before the settings have its fold: its row is ahead of its volume.
        if let left = unsaved.values.first(where: { $0.output.uid == uid }), left.given != nil {
            return min(100, position * left.rowBefore)
        }
        // Another output's own volume may be back up (S545).
        guard let key = undecided.first(where: { memory.folds?[$0]?.uid == uid }),
              let record = undecidedRecord(key), record.confirmed else { return position }
        let level = looks[key]?.level ?? AscMasterLevel(position: 1, db: .nan)   // unread: no position at all would count as 0
        return position * asc_master_for_gain(asc_master_record_wait_gain_db(record, level)) / 100
    }

    private func sharedPosition(_ isDefault: Bool) -> Double {
        if let output, let reading, let record = undecidedRecord(output.key), isDefault || !anchored.contains(output.key) {
            guard !isDefault else { return asc_master_for_gain(asc_master_record_wait_gain_db(record, reading.level)) }
            if held || silence != nil || (record.confirmed && record.seen.position <= 0) { return 0 }
            let known = memory.last.map { $0.gainDb ?? -.infinity } ?? asc_master_position_db(host.inAppMaster())
            guard record.confirmed else {
                let fell = asc_master_record_arrival(record, arrival(of: output, reading, memory.last)).fell_db
                return asc_master_for_gain(known + fell)
            }
            guard arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME) else { return asc_master_for_gain(known) }
            return VolumeCurve.position(gain: asc_master_gains(master(under: record)).others)
        }
        return decidedPosition(isDefault)
    }

    /// The master at an output whose volume may be back up: no higher than the last level seen (S545).
    private func master(under record: AscMasterRecord) -> AscMaster {
        var master = self.master()
        if record.seen.db < master.level.db { master.level = record.seen }
        return master
    }

    /// The default output changes before its record is decided: the others take along the gain they have there (S545).
    private func keepGain() {
        guard streaming, let output, waitsForRecord(output.key), let record = undecidedRecord(output.key), record.confirmed,
              arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME) else { return }
        let gain = asc_master_saved(master(under: record), Self.saved(memory.last)).gain_db
        memory.last?.gainDb = gain.isFinite ? gain : nil
    }

    private func waitsForRecord(_ key: String) -> Bool { undecided.contains(key) && !anchored.contains(key) }

    private func undecidedRecord(_ key: String) -> AscMasterRecord? {
        undecided.contains(key) ? memory.folds?[key]?.record : nil
    }

    private func decidedPosition(_ isDefault: Bool) -> Double {
        // Passed on as it is, so a master of 100 stays exactly 1.
        guard isSystemVolume else { return held && !isDefault ? 0 : host.inAppMaster() }
        if let fold = fold ?? waiting {
            guard isDefault else { return held || silence != nil ? 0 : others(until: fold) }
            // Its row is ahead of the output, and the user may set it meanwhile.
            var before = fold.before
            if fold.isAgain, let record = memory.folds?[fold.output.key]?.record, let level = reading?.level {
                before = asc_master_for_gain(asc_master_record_wait_gain_db(record, level))
            }
            return min(100, before * fold.rowBefore)
        }
        let gains = asc_master_gains(master())
        return VolumeCurve.position(gain: isDefault ? gains.default_output : gains.others)
    }

    /// AudioSync's own master as the settings keep it for older versions, 0 to 100 (S516): where one
    /// may play the other speakers, once a system volume is the master.
    var forOlderVersions: Double {
        // While a fold is on its way the settings keep theirs (S545).
        if let output, unsaved[output.key] != nil || undecidedRecord(output.key)?.confirmed == false { return host.savedMaster() }
        guard let last = memory.last, last.systemVolume else { return host.inAppMaster() }
        // During a fold `last` counts it as through, and the output doesn't show it yet.
        let here = fold == nil && output.map(arrivalKind) == UInt32(ASC_MASTER_ARRIVAL_SAME)
        return asc_master_for_older(Self.saved(last), master(), here)
    }

    /// How far under their rows the others play, in whole dB; nil while they
    /// are silent and where the master is AudioSync's own.
    var othersUnderDb: Int? {
        guard isSystemVolume else { return nil }
        let db = asc_master_position_db(position(for: nil))
        return db.isFinite ? Int((-db).rounded()) : nil
    }

    /// The row of a speaker that plays for the first time (S503), `uid` nil
    /// for an AirPlay one; nil for the default output, whose row the fold
    /// sets, and where the master is AudioSync's own.
    func firstRow(of uid: String?) -> Double? {
        guard isSystemVolume, uid == nil || uid != output?.uid else { return nil }
        let gain = (fold ?? waiting).map { asc_master_position_db(others(until: $0)) }
            ?? asc_master_saved(master(), Self.saved(memory.last)).gain_db
        return asc_master_first_row(uid == nil, gain)
    }

    /// The master position the others play with until `fold` is through.
    private func others(until fold: Fold) -> Double {
        let fell = fold.id == waiting?.id ? turnedDownDb : fold.arrival.fell_db
        return fell < 0 ? asc_master_for_gain(asc_master_position_db(fold.before) + fell) : fold.before
    }

    /// How far the user turned the Mac down while the fold waits (S502).
    private var turnedDownDb: Double {
        guard let turnedFrom, let reading else { return 0 }
        return asc_master_turned_down(turnedFrom, reading.level)
    }

    private func master() -> AscMaster {
        let level = reading?.level ?? AscMasterLevel(position: host.inAppMaster() / 100, db: 0)
        return AscMaster(model: model, level: level, offset: offset, muted: reading?.muted ?? false, held: held)
    }

    // MARK: Following macOS

    /// `next` is macOS's default output now: from its change notice and from
    /// every device list. Writes nothing, except the fold of an output new
    /// to a session that plays.
    func follow(_ next: Output?) {
        let sameOutput = next?.isSame(as: output) ?? (output == nil)
        let before = reading
        let oldKey = output?.key
        let isJack = !sameOutput && next?.uid == output?.uid
        let wasMuted = reading?.muted == true
        let wasHeld = streaming && held
        let keptGain = memory.last?.gainDb
        let wasSilent = reading?.isSilent == true || (isJack && recent[.unmute] != nil)
        // Streaming, every move is stored already; a fold on its way has its own position.
        var restedAt = streaming || fold != nil ? nil : reading?.isSilent == true ? reading?.position : silentAt
        let restedOn = output
        let isReplugged = sameOutput && next?.device != output?.device
        let number = shown
        let passing = passed
        if !sameOutput, !isJack { recent = [:] }
        if !sameOutput {
            keepGain()
            closeFold()
            asked = nil
            afterSwap = nil
        }
        let found = next.map { DeviceVolumeControls.find(on: $0.device, access) } ?? DeviceVolumeControls()
        if next != output || found != controls {
            stopListening()
            controls = found
            if !sameOutput || reading == nil { pickReading(of: next) }
            if let next {
                for control in found.all {
                    _ = access.listen(next.device, control) { [weak self] in
                        self?.schedule { self?.volumeChanged() }
                    }
                }
            }
        }
        let wasReadable = reading != nil
        let turnedDown = turnedDownDb
        output = next
        let now = read(mutedBefore: sameOutput && wasMuted, arrives: !sameOutput)
        if isJack { note(.jack) }
        if isJack, let now, let before {
            var first = now.levels == before.levels ? now : before
            if let beforeSwap, beforeSwap.levels == before.levels, beforeSwap.takesIn(now.levels) {
                if restedAt != nil { restedAt = beforeSwap.from }   // some of the jack's volume came before its source
                if !beforeSwap.inFold { undo(beforeSwap, oldKey) }
                if now.levels != before.levels { first.levels = beforeSwap.first }
            }
            if streaming { afterSwap = swap(from: first, now) }
        }
        if !sameOutput { beforeSwap = nil }
        if let now, sameOutput, wasReadable {
            take(now, from: passing)
            if isReplugged, wasSilent || wasHeld, !now.isSilent {
                memory.last?.gainDb = keptGain
                hold(restedOn, at: restedAt)
                releaseIfMoved()
            }
            return
        }
        if now == nil { closeFold() }
        if wasSilent { hold(restedOn, at: restedAt) }
        reading = now
        // Another default output is as far down as the last one was turned.
        if !sameOutput, turnedFrom != nil, var from = now?.level {
            from.db -= turnedDown
            turnedFrom = from
        }
        if !isJack { releaseIfMoved() }   // a jack's volume may still be the old source's
        if let next, !sameOutput, written[next.key] != nil { noteWrite() }
        if let now, let next, memory.balances[next.key] == nil { learnBalance(now) }
        guard !sameOutput || wasReadable != (now != nil) else { return }
        // Off, only the master's own value moves over; K waits for the next start.
        if streaming || (now == nil && next != nil && memory.last?.systemVolume == true) { arrive() }
        renumbered(from: sameOutput ? number : nil)
        changed()
    }

    /// AudioSync itself has moved the slider from `number`; nil for another output's, whose jack may have moved it already.
    private func renumbered(from number: Double?) {
        if number.map({ abs(shown - $0) > 0.01 }) ?? true { epoch += 1 }
    }

    /// The output that goes was muted or at 0, so the others stay silent until the
    /// user's next move (S506).
    private func hold(_ left: Output?, at position: Double?) {
        held = true
        afterSwap?.last?.silent = true
        guard let last = memory.last else { return }
        memory.last?.silent = true
        if let position, last.systemVolume, last.output == left?.uid, last.source == left?.source {
            memory.last?.position = position   // found there again, it wasn't moved in between
            memory.last?.isUnread = nil
        }
        save()
        changed()
    }

    /// The user moved the master or unmuted.
    private func endHold() {
        held = false
        fold?.arrival.saved.silent = false
        // During a fold `last` is what a crash goes on from.
        guard streaming && fold != nil || (!streaming || waiting != nil) && reading?.isSilent == false,
              memory.last?.silent == true, memory.last?.gainDb != nil else { return }
        memory.last?.silent = false
        save()
    }

    /// Nothing streams, and the output the silence was kept for is back at
    /// another level, so the user moved it meanwhile (S506).
    private func releaseIfMoved() {
        guard !streaming, let output, let reading, let last = memory.last, last.silent,
              arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME),
              abs(last.position - reading.position) > 1e-4 else { return }
        guard last.isUnread == true, abs(last.position - reading.position) < Self.halfStep else { return endHold() }
        memory.last?.position = reading.position   // AudioSync's own fold, not a move
        memory.last?.isUnread = nil
        save()
    }

    private func note(_ event: Recent) {
        swaps += 1
        let id = swaps
        recent[event] = id
        after(Self.settleTime) { [weak self] in
            guard let self, self.recent[event] == id else { return }
            self.recent[event] = nil
            if event == .jack { self.releaseIfMoved() }
        }
    }

    /// Core Audio's service restarted and dropped its listeners (S335).
    func restarted() {
        stopListening()
        controls = DeviceVolumeControls()
    }

    /// A session starts with the default output `now`, whose own sound it has
    /// `silenced` or, with no speaker on, leaves playing.
    func start(_ now: Output?, silenced: Bool = true) {
        follow(now)
        streaming = true
        silencing = silenced
        beforeSwap = nil
        let number = shown
        arrive()
        renumbered(from: number)
        changed()
    }

    /// The session silences the default output's own sound from now on, or lets it play again.
    func silences(_ on: Bool) {
        guard on != silencing else { return }
        silencing = on
        let number = shown
        if on, waiting != nil || output.map({ undecided.contains($0.key) }) == true { arrive() }
        renumbered(from: number)
        changed()
    }

    /// Whether a speaker that is on can be heard, or is about to be: from then on the Mac's volume counts for it (S502).
    func joins(_ speaker: Bool) {
        if !speaker || waiting == nil { turnedFrom = nil } else if turnedFrom == nil { turnedFrom = reading?.level }
    }

    /// Nothing is written: the default output keeps the level it has (S494).
    func stop() {
        if let waiting = fold {
            // It keeps waiting, but a quit from here on must not fold again.
            let now = reading
            settle(waiting, waiting.target, isOver: false)
            markUnread()
            fold = waiting
            reading = now
            reading = read() ?? now
        }
        streaming = false
        waiting = nil
        turnedFrom = nil
        afterSwap = nil
    }

    /// Output `old` is listed under the new UID `new` (S384). It stays the last
    /// default output under `old`: the new port's level isn't the user's (S506).
    func moved(_ old: String, to new: String) {
        guard memory.folded.remove(old) != nil || memory.last?.output == old else { return }
        memory.folded.insert(new)
        if let level = memory.heard.removeValue(forKey: old) { memory.heard[new] = level }
        if let levels = memory.balances.removeValue(forKey: old) { memory.balances[new] = levels }
        save()
    }

    private func stopListening() {
        guard let output else { return }
        for control in controls.all { access.stopListening(output.device, control) }
    }

    private func volumeChanged() {
        guard !writing, reading != nil, var swapped = output else { return }
        if let source = access.dataSource(swapped.device), source != swapped.source {
            swapped.source = source
            return follow(swapped)
        }
        // A device that doesn't answer for a moment keeps its level; one that is gone stops being the default.
        let passing = passed
        guard let now = read(mutedBefore: reading?.muted == true) else { return }
        take(now, from: passing)
    }

    /// `passing`: what the output showed instead of `reading`.
    private func take(_ now: Reading, from passing: Reading? = nil) {
        guard let before = reading, now != before else { return }
        let number = shown
        let passing = now.levels == before.levels ? nil : passing
        if before.isSilent, !now.isSilent {
            note(.unmute)
            silentAt = before.position
        }
        let mayBeOwn = isAsked(now) && !askedShown
        if isAsked(now) { askedShown = true }
        if let fold {
            if now.levels != before.levels {
                afterSwap = nil
                beforeSwap = swap(from: before, now)
                beforeSwap?.inFold = true
            }
            // Another level is the user's move in macOS, or a headphone jack's, which says so within `settleTime`.
            let isMove = now.levels != before.levels && !fold.isShown(now, orFound: true)
            guard isMove, output?.source == nil else {
                if fold.isShown(now) { shows(fold, now) } else { reading = now }
                renumbered(from: number)
                if isMove { after(Self.settleTime) { [weak self] in self?.giveWay(fold.id, from: passing, to: now.levels) } }
                return changed()
            }
            overtakes(fold, from: passing ?? before)
            if passing != nil { epoch += 1 }
        } else if let passing, !isSent(now.levels) {
            goOn(from: passing)
            epoch += 1
        }
        if var swap = afterSwap, now.levels != before.levels {
            afterSwap = nil
            if swap.takesIn(now.levels) {
                memory.last = swap.last
                if let output {
                    leftFolds[output.key] = swap.left
                    memory.balances[output.key] = swap.balance
                }
                reading = now
                learnBalance(now)
                swap.levels = now.levels
                afterSwap = swap
                arrive()
                renumbered(from: before.position * 100)
                return changed()
            }
        }
        var swap = output?.source == nil ? nil : swap(from: before, now)
        if swap != nil, let run = beforeSwap, !run.inFold, run.levels == before.levels, run.takesIn(now.levels) {
            swap = run
            swap?.levels = now.levels
        }
        reading = now
        if now.levels != before.levels { learnBalance(now) }
        // A press of mute on an output without one goes to 0, and is no move.
        let isMute = asked == 0 && zip(now.levels, before.levels).allSatisfy { $0 <= 1e-4 || abs($0 - $1) <= 1e-4 }
        let moved = !isMute && abs(now.position - before.position) > 1e-4
        let isUnmuted = before.muted && !now.muted
        if recent[.jack] == nil, moved || isUnmuted { endHold() }   // else it may be the new source's
        noteShown(after: before.levels)
        // It may be the jack's, and the slider was taken before it came.
        if !streaming, recent[.jack] != nil { renumbered(from: number) }
        if streaming { remember() }
        if swap != nil {
            if mayBeOwn { swap?.mayBeOwn = true }
            beforeSwap = swap
        }
        changed()
    }

    /// No other source came with `levels`, so the user moved the volume before the fold showed.
    private func giveWay(_ id: Int, from passing: Reading?, to levels: [Double]) {
        guard let fold, fold.id == id, let now = reading, now.levels == levels else { return }
        overtakes(fold, from: passing ?? fold.found)
        epoch += 1
        reading?.muted = now.muted
        take(now)
        beforeSwap = nil
    }

    /// The user moved the volume from `level` before the output showed `fold`.
    private func overtakes(_ fold: Fold, from level: Reading) {
        settle(fold, fold.asked.to_zero ? fold.target : level)
        if fold.asked.to_zero { host.foldPresetsWhole() }
    }

    /// The last change was the jack's, so what was learned from it goes back.
    private func undo(_ swap: Swap, _ key: String?) {
        let gain = { (last: MasterMemory.Last?) -> Double in
            guard let last, !last.silent, let gain = last.gainDb else { return -.infinity }
            return gain
        }
        // Where it can't be told from the user's own move, the quieter one counts.
        if !swap.mayBeOwn || gain(swap.last) < gain(memory.last) { memory.last = swap.last }
        if let key { memory.balances[key] = swap.balance }
        save()
    }

    private func swap(from first: Reading, _ now: Reading) -> Swap {
        swaps += 1
        let key = output?.key ?? ""
        let swap = Swap(id: swaps, last: memory.last, from: first.position, first: first.levels, levels: now.levels,
                        balance: memory.balances[key], left: leftFolds[key])
        after(Self.settleTime) { [weak self] in
            if self?.beforeSwap?.id == swap.id { self?.beforeSwap = nil }
            if self?.afterSwap?.id == swap.id { self?.afterSwap = nil }
        }
        return swap
    }

    /// Every other speaker keeps its gain while the output is at `level`, and moves with the volume from there.
    private func goOn(from level: Reading) {
        let gain = asc_master_saved(master(), Self.saved(memory.last)).gain_db
        guard gain.isFinite else { return }
        offset = AscMasterOffset(k_db: gain - level.db, anchor_db: level.db)
        guard !streaming, output.map(arrivalKind) == UInt32(ASC_MASTER_ARRIVAL_SAME) else { return }
        memory.last?.kDb = offset.k_db
        memory.last?.anchorDb = offset.anchor_db
        save()
    }

    /// What the output shows; a level from before its fold leaves the one that counts.
    /// `mutedBefore`: what counts while the mute doesn't answer.
    private func read(mutedBefore: Bool = false, arrives: Bool = false) -> Reading? {
        guard var now = readOutput(mutedBefore) else { return nil }
        guard !arrives, let reading, isOlder(now.levels, than: reading.levels) else {
            passed = nil
            return now
        }
        passed = now.position > 0 ? now : nil
        (now.position, now.db, now.levels) = (reading.position, reading.db, reading.levels)
        return now
    }

    private func readOutput(_ mutedBefore: Bool) -> Reading? {
        guard let device = output?.device, !controls.volume.isEmpty else { return nil }
        let volume = controls.read(device, access)
        let levels = controls.volume.compactMap { access.read(device, DeviceVolumeControl(part: .volume, element: $0)) }
        guard let position = volume.volume,
              let db = db(of: levels, at: position, device, controls, curve),
              position <= 0 || db.isFinite else { return nil }
        return Reading(position: position, db: db, muted: volume.muted ?? (mutedBefore && !controls.mute.isEmpty), levels: levels)
    }

    /// How an output's volume is turned into dB (S521).
    private struct Readings {
        let range: ClosedRange<Double>?
        /// How far the conversions miss at a quarter, a half and three quarters of it.
        let misses: [Double]
        var hasTwo: Bool { !misses.allSatisfy { $0 <= 2 } }   // whole steps miss by less
        var curve: SpeakerCurve?
        /// The check each curve failed.
        var failed: [String] = []
    }

    private func readings(of output: Output, _ element: AudioObjectPropertyElement) -> Readings {
        let range = access.dbRange(output.device, element)
        var found = Readings(range: range, misses: [0.25, 0.5, 0.75].map { part -> Double in
            guard let range else { return .infinity }
            let db = range.lowerBound + part * (range.upperBound - range.lowerBound)
            let back = access.position(of: db, output.device, element).flatMap { access.db(at: $0, output.device, element) }
            return back.map { abs($0 - db) } ?? .infinity
        })
        guard found.hasTwo else { return found }
        for (known, mismatch) in curves {
            guard let check = mismatch ?? known.mismatch(of: output, element, range: range, on: access) else {
                found.curve = known
                break
            }
            found.failed.append(check)
        }
        return found
    }

    /// How `next`'s volume is turned into dB while AudioSync follows it (S521); sets nothing.
    private func pickReading(of next: Output?) {
        (hasTwoReadings, curve) = (false, nil)
        guard let next, let element = controls.volume.first else { return }
        let found = readings(of: next, element)
        (hasTwoReadings, curve) = (found.hasTwo, found.curve)
        log {
            let text = { (value: Double?) -> String in value.map { String(format: "%.1f", $0) } ?? "?" }
            let position = self.controls.read(next.device, self.access).volume
            let property = self.access.readDb(next.device, element)
            let converted = position.flatMap { self.access.db(at: $0, next.device, element) }
            let version = self.access.macOS
            var parts = ["volume readings, case \(!self.hasTwoReadings ? 1 : self.curve != nil ? 2 : 3)"]
            parts.append("the conversions \(self.hasTwoReadings ? "disagree by" : "agree within") \(text(found.misses.max())) dB")
            parts.append("range \(text(found.range?.lowerBound)) to \(text(found.range?.upperBound)) dB")
            parts.append("at \(position.map { String(format: "%.3f", $0) } ?? "?") it reads \(text(property)) and \(text(converted)) dB")
            parts.append("\(self.access.model), macOS \(version.majorVersion).\(version.minorVersion).\(version.patchVersion)")
            if self.hasTwoReadings, self.curve == nil { parts.append("no curve: " + found.failed.joined(separator: ", ")) }
            return "[AudioSync] master: " + parts.joined(separator: "; ")
        }
    }

    /// The dB K is counted on, as `MasterMemory` keeps it.
    private var basis: String? { basisKey(hasTwoReadings, curve) }

    private func basisKey(_ hasTwo: Bool, _ curve: SpeakerCurve?) -> String? {
        hasTwo ? curve?.key ?? access.model + " device" : nil
    }

    // MARK: The user's moves

    /// The user set the master to `level`, 0 to 100; false where the master
    /// is AudioSync's own and the app sets it.
    func set(_ level: Double, by source: MasterSource) -> Bool {
        guard let device = output?.device, let now = reading else { return false }
        let level = MasterMute.snapped(level)
        afterSwap = nil
        var wrote = false
        if source == .mute, level == 0, !controls.mute.isEmpty {
            wrote = write(mute: true, device)
        } else {
            if source == .mute, level == 0, asc_master_unmute_keeps(now.position * 100, true) { heard(now.position * 100) }
            let levels = channelLevels(level / 100)
            asked = levels.reduce(0, +) / Double(max(1, levels.count))
            // The level goes first so the unmute never plays the old one; a refused level keeps the mute.
            if write(levels, device) { wrote = true } else { asked = nil }
            // A fold not shown yet gives way: every speaker moves from the level it found (S502).
            // After an old master of 0 it stays, and keeps the level found silent until the output leaves it.
            if wrote, let fold, !fold.asked.to_zero {
                settle(fold, fold.found)
                if reading != nil, now.levels != fold.found.levels { (reading, epoch) = (now, epoch + 1) }
            }
            if wrote, now.muted, level > 0 { _ = write(mute: false, device) }
        }
        // A press of mute is no move that ends the held silence.
        wroteByUser(now, endsHold: wrote && (level > 0 || source != .mute))
        return true
    }

    /// What to write to each volume control for a mean of `position`: the
    /// channels move together and stop when the louder one is at its top.
    private func channelLevels(_ position: Double) -> [Double] {
        guard controls.volume.count > 1, let output, let shares = memory.balances[output.key], shares.count == controls.volume.count,
              let top = shares.max(), top > 0 else { return controls.volume.map { _ in position } }
        let factor = min(position * Double(shares.count) / shares.reduce(0, +), 1 / top)
        return shares.map { $0 * factor }
    }

    /// Takes the channels' volumes as the user's balance, unless AudioSync's
    /// own write may still be showing or they only differ by rounding.
    private func learnBalance(_ now: Reading) {
        guard now.levels.count > 1, let output, written[output.key] == nil, let top = now.levels.max(), top > 0 else { return }
        if let known = memory.balances[output.key], known.count == now.levels.count {
            // Some volume gives each channel this level once it is rounded.
            let least = zip(now.levels, known).map { ($0 - Self.halfStep) / max($1, 1e-6) }.max() ?? 0
            let most = zip(now.levels, known).map { ($0 + Self.halfStep) / max($1, 1e-6) }.min() ?? 0
            if least <= most { return }
        }
        memory.balances[output.key] = now.levels
        save()
    }

    /// Writes one level per volume control; false when the output refused them all.
    private func write(_ levels: [Double], _ device: AudioDeviceID) -> Bool {
        noteWrite()
        writing = true   // no level counts between one channel and the next
        defer { writing = false }
        let wrote = zip(controls.volume, levels).map {
            access.write(device, DeviceVolumeControl(part: .volume, element: $0), $1)
        }.contains(noErr)
        // One that changes nothing never shows, unless another is still to show before it.
        if wrote, let output, let reading, reading.levels != levels || sent[output.key]?.isEmpty == false {
            sent[output.key, default: []].append((reading.levels, levels))
        }
        return wrote
    }

    /// How far channel `channel` of `levels` is from the nearest of `writes`.
    private func off(_ levels: [Double], _ channel: Int, _ writes: [[Double]]) -> Double {
        writes.filter { $0.count == levels.count }.map { abs($0[channel] - levels[channel]) }.min() ?? .infinity
    }

    /// A channel shows what was written before the fold, and nothing since is as near. `known`: the volume that counts.
    private func isOlder(_ levels: [Double], than known: [Double]) -> Bool {
        guard let output, let older = older[output.key]?.levels else { return false }
        let since = (sent[output.key] ?? []).map(\.to) + [known]
        return levels.indices.contains {
            let apart = off(levels, $0, older)
            return apart < Self.halfStep && apart < off(levels, $0, since)
        }
    }

    /// AudioSync wrote it since the fold.
    private func isSent(_ levels: [Double]) -> Bool {
        guard let output, let sent = sent[output.key] else { return false }
        return levels.indices.contains { off(levels, $0, sent.map(\.to)) < Self.halfStep }
    }

    private func noteWrite() {
        guard let output else { return }
        writes += 1
        let write = writes
        written[output.key] = write
        after(Self.lateTime) { [weak self] in
            // Away from that output nobody saw what its writes did; the time starts again once it is back.
            guard let self, self.output?.key == output.key, self.written[output.key] == write else { return }
            self.written[output.key] = nil
            if self.older[output.key] == nil { self.sent[output.key] = nil }
        }
    }

    /// The user's unmute: the mute alone goes, so the level stays. At 0
    /// without a mute it goes to a level the master really had here.
    func unmute() {
        guard let output, let now = reading else { return }
        let device = output.device
        guard now.muted else {
            if MasterMute.isMuted(shown) {
                _ = set(asc_master_unmute_to(memory.heard[output.key] ?? -1, memory.lastHeard ?? -1), by: .mute)
            }
            return
        }
        wroteByUser(now, endsHold: write(mute: false, device))
    }

    private func heard(_ level: Double) {
        guard let output else { return }
        memory.heard[output.key] = level
        memory.lastHeard = level
    }

    private func wroteByUser(_ before: Reading, endsHold: Bool) {
        let now = read(mutedBefore: before.muted) ?? before
        if fold == nil { reading = now } else { take(now) }
        if endsHold {
            endHold()
            afterSwap?.last?.silent = false
        }
        noteShown(after: before.levels)
        if asked != nil {
            let write = writes
            after(Self.settleTime) { [weak self] in
                guard let self, self.writes == write, self.asked != nil else { return }
                self.asked = nil
                self.changed()
            }
        }
        if streaming { remember() }
        changed()
    }

    private func isAsked(_ now: Reading) -> Bool { asked.map { abs($0 - now.position) < Self.halfStep } ?? false }

    /// `known`: the volume before what shows now.
    private func noteShown(after known: [Double]) {
        if let reading, isAsked(reading) { askedShown = true }
        if let asked, let reading, abs(asked - reading.position) < 0.005 { self.asked = nil }
        guard let output, let levels = reading?.levels, levels != known, let writes = sent[output.key] else { return }
        let offs = writes.map { off(levels, from: $0.from, to: $0.to) }
        if let least = offs.min(), least.isFinite, let at = offs.firstIndex(of: least) {
            sent[output.key]?.removeFirst(at + 1)   // it shows, and what was written before it never will
        }
    }

    /// How far `levels` are from a write, infinite until every channel shows it.
    private func off(_ levels: [Double], from: [Double], to: [Double]) -> Double {
        guard from.count == levels.count, to.count == levels.count else { return .infinity }
        let offs = levels.indices.map { (to: abs(levels[$0] - to[$0]), from: abs(levels[$0] - from[$0])) }
        let shows = offs.allSatisfy { $0.to < Self.halfStep && $0.to <= $0.from } && offs.contains { $0.to < $0.from }
        return shows ? offs.map(\.to).max() ?? 0 : .infinity
    }

    private func write(mute: Bool, _ device: AudioDeviceID) -> Bool {
        controls.mute.map { access.write(device, DeviceVolumeControl(part: .mute, element: $0), mute ? 1 : 0) }
            .contains(noErr)
    }

    /// AudioSync's own master moved, by the user or a preset.
    func inAppMoved() {
        guard !isSystemVolume else { return }
        held = false
        if memory.last?.systemVolume == false { remember() }
    }

    // MARK: Starts and changes of the default output

    /// `output` as a start takes it when it reads `found`.
    private func arrival(of output: Output, _ found: Reading, _ last: MasterMemory.Last?) -> AscMasterArrival {
        let row = host.row(output.uid)
        return AscMasterArrival(
            arrival: arrivalKind(output), old_master: host.inAppMaster(), saved: saved(last, for: output, at: found),
            found: found.level, muted: found.muted, lowest_db: lowestDb(output.device, from: found) ?? found.db,
            folded: memory.folded.contains(output.uid), has_row: row != nil, row: row ?? 0, fell_db: turnedDownDb)
    }

    /// `last`, with the gain the others had. Where another curve counts now they get no more than the old one gives
    /// here, so a volume turned down since turns them down too (S521).
    private func saved(_ last: MasterMemory.Last?, for output: Output, at found: Reading) -> AscSavedMaster {
        var saved = Self.saved(last)
        guard let last, isRecounted(last, for: output), let old = curves.first(where: { $0.curve.key == last.basis })?.curve
        else { return saved }
        let level = AscMasterLevel(position: found.position, db: old.db(at: found.position))
        let then = AscMaster(model: model, level: level, offset: saved.offset, muted: false, held: false)
        saved.gain_db = min(saved.gain_db, asc_master_saved(then, saved).gain_db)
        return saved
    }

    /// `last` is `output`'s, with K on another dB than the one that counts now (S521).
    private func isRecounted(_ last: MasterMemory.Last, for output: Output) -> Bool {
        last.systemVolume && last.output == output.uid && last.source == output.source && last.basis != basis
    }

    /// Whether the presets lose the old master once a session starts, asked before a recall takes their rows (S516).
    var losesOldMaster: Bool {
        guard let output, let found = reading else { return false }
        let now = arrival(of: output, found, memory.last)
        return asc_master_loses_old(now, false, found.level) && !asc_master_lower(now).to_zero
    }

    /// The fold, K and what the others keep, for the default output now. `again`: the record of a fold an earlier run
    /// didn't finish, which `isShown` or is asked for once more (S545).
    private func arrive(_ again: AscMasterRecord? = nil, isShown: Bool = false) {
        guard fold == nil else { return }   // it waits on, across a stop and a start
        waiting = nil
        defer { if waiting == nil { turnedFrom = nil } }
        guard let output, let found = reading else { return arriveInApp() }
        if undecided.contains(output.key) {
            look(at: output)
            if undecidedRecord(output.key)?.confirmed == true, arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_CHANGED) {
                anchored.insert(output.key)
            }
            guard anchored.contains(output.key) else { return }
        }
        // The fold of an output left and back again may still be on its way.
        let left = leftFolds.removeValue(forKey: output.key).flatMap { left -> Fold? in
            guard left.isShown(found) else { return left }
            if unsaved[output.key] != nil { finish(left) }   // its row goes with the dB it reads, not the one asked for
            return nil
        }
        let isSame = arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME)
        let last = left != nil && isSame ? left?.last : memory.last
        if let last, isRecounted(last, for: output) {
            log { "[AudioSync] master: the dB the others were counted on no longer match: \(last.basis ?? "one reading"), "
                + "now \(self.basis ?? "one reading")" }
        }
        var first = left?.found ?? found
        if let left, left.basis != basis {   // found by a reading that no longer counts (S521)
            first.db = first.position == found.position ? found.db : db(at: first.position, output.device) ?? found.db
        }
        var arrival = self.arrival(of: output, found, last)
        if let left, isSame {
            arrival = left.arrival
        } else if let left {
            (arrival.found, arrival.folded) = (first.level, left.arrival.folded)
            (arrival.has_row, arrival.row) = (left.arrival.has_row, left.arrival.row)
        }
        if let again {
            let own = arrival   // its row is still the one from before the fold, where it has one
            arrival = asc_master_record_arrival(again, own)
            (arrival.has_row, arrival.row) = (own.has_row, own.row)
        }
        let asked = left?.asked ?? again.map {
            AscMasterWrite(writes: true, to_zero: $0.asked.position <= 0, level_db: $0.asked.db)
        } ?? asc_master_lower(arrival)
        let wanted = left?.wanted ?? again.map { zip(channelLevels($0.asked.position), found.levels).map(min) }
            ?? (asked.writes ? lowered(asked, from: found, output.device) : [])
        let earlier = again.map {
            Reading(position: $0.found.position, db: $0.found.db, muted: found.muted, levels: found.levels)
        }
        let update = arrival.arrival == UInt32(ASC_MASTER_ARRIVAL_UPDATE)
        let before = update ? host.inAppMaster() : asc_master_for_gain(last?.gainDb ?? -.infinity)
        folds += 1
        let arriving = Fold(id: folds, output: output, arrival: arrival, asked: asked, wanted: wanted,
                            found: earlier ?? first,
                            over: left?.over ?? (isShown ? again?.found : nil) ?? found.level, isAgain: again != nil,
                            last: last, noticeShown: memory.noticeShown, before: before, curve: curve, basis: basis,
                            given: left?.given)
        // One with nothing to write, as at volume 0, waits too: the others' gain counts from the volume it has then.
        let waits = !silencing && left == nil && before > 0 && !arrival.folded
            && (update || arrival.arrival == UInt32(ASC_MASTER_ARRIVAL_CHANGED))
        guard asked.writes || waits else { return settle(arriving, nil) }
        held = arrival.saved.silent
        guard silencing || left != nil else {
            waiting = arriving
            return
        }
        if asked.to_zero {   // the old master was at 0, so nobody heard the level found
            memory.heard[output.key] = nil
            memory.lastHeard = nil
        }
        fold = arriving
        self.asked = nil   // the fold takes the place of a move right before it
        guard record(arriving, isNew: left == nil && again == nil) else { return settle(arriving, read()) }
        if isShown { return settle(arriving, found) }
        let moves = sent[output.key]?.count ?? 0
        let wrote = left != nil || write(wanted, output.device)
        guard fold != nil else { return }   // a listener showed it already
        if left != nil {
            older[output.key]?.fold = arriving.id
        } else if wrote, let writes = sent[output.key] {
            older[output.key] = (arriving.id, writes.prefix(moves).map(\.to))
            sent[output.key] = Array(writes.dropFirst(moves))
        }
        after(Self.lateFold) { [weak self] in self?.giveUp(arriving.id) }
        let now = read()
        if let now, arriving.isShown(now) { return shows(arriving, now) }
        if !wrote { return settle(arriving, now) }
        reading = now ?? found   // one channel may show it before the other
        keepAsThrough(arriving)
    }

    /// Before its write a new fold's record is saved; false where that failed, and then nothing is written (S545).
    private func record(_ fold: Fold, isNew: Bool) -> Bool {
        let key = fold.output.key
        unsaved[key] = fold
        guard isNew else { return true }
        var asked = fold.target.level
        if curve == nil, let db = db(at: asked.position, fold.output.device) { asked.db = db }
        var moves = (sent[key] ?? []).map { $0.to.reduce(0, +) / Double(max(1, $0.to.count)) }
        for count in fold.wanted.indices.dropFirst() {
            let half = fold.wanted.prefix(count) + fold.found.levels.dropFirst(count)
            moves.append(half.reduce(0, +) / Double(half.count))
        }
        memory.folds = memory.folds ?? [:]
        memory.folds?[key] = FoldRecord(uid: fold.output.uid, asc_master_record(fold.arrival, asked, host.savedMaster()),
                                        moves: moves, basis: basis)
        if host.saveFirst(toSave) { return true }
        memory.folds?[key] = nil
        return false
    }

    /// The write is on its way: every speaker already counts it as through, but the settings only as asked for (S545).
    private func keepAsThrough(_ fold: Fold) {
        let settled = asc_master_settle(fold.arrival, true, fold.target.level)
        guard settled.settled else { return }
        memory.folded.insert(fold.output.uid)
        memory.fresh = false
        keep(settled.saved, fold.output)
        markUnread()
        if settled.has_row {
            self.fold?.given = (settled.row, fold.target.level)
            unsaved[fold.output.key]?.given = (settled.row, fold.target.level)
        }
        giveRow(fold, settled, fold.target.level)
        foldPresets(fold, true, fold.target.level)
    }

    /// The row of `fold`'s output: what `settled` says, or the one the user set since, moved by what the volume
    /// moved (S502).
    private func giveRow(_ fold: Fold, _ settled: AscMasterSettled, _ level: AscMasterLevel) {
        guard settled.has_row else { return }
        var row = settled.row
        if let given = fold.given, let now = host.row(fold.output.uid), now != given.row {
            row = asc_master_moved_row(fold.arrival, now, given.level, level)
        }
        host.setRow(fold.output.uid, row)
    }

    private func foldPresets(_ fold: Fold, _ wrote: Bool, _ level: AscMasterLevel) {
        if asc_master_loses_old(fold.arrival, wrote, level) { host.foldPresetsWhole() }
        guard !fold.arrival.folded else { return }
        host.foldPresets(fold.output.uid, { asc_master_preset_row(fold.arrival, wrote, level, $0) }, {
            asc_master_moved_row(fold.arrival, $0, fold.given?.level ?? level, level)
        })
    }

    private func markUnread() {
        memory.last?.isUnread = true
        save()
    }

    /// The output had its time: what it shows now counts.
    private func giveUp(_ id: Int) {
        if fold?.id != id, let left = unsaved.values.first(where: { $0.id == id }), !lacksZero(left, level(of: left.output)) {
            finish(left)
            host.changed()
        }
        leftFolds = leftFolds.filter { $0.value.id != id || unsaved[$0.key] != nil }
        let olds = older.count
        older = older.filter { $0.value.fold != id }
        sent = sent.filter { written[$0.key] != nil || older[$0.key] != nil }
        let number = shown
        if let fold, fold.id == id {
            let now = read() ?? reading
            guard !lacksZero(fold, now?.level) else { return }
            settle(fold, now)
        } else if older.count < olds, let now = read(), now.levels != reading?.levels {
            if now.position > 0 { goOn(from: now) }
            reading = now
            if streaming { remember() }
        } else {
            return
        }
        renumbered(from: number)
        changed()
    }

    /// The output doesn't show the 0 asked for. No row carries a 0, so that wait has no end (S545).
    private func lacksZero(_ fold: Fold, _ level: AscMasterLevel?) -> Bool {
        guard fold.asked.to_zero, let level, let record = memory.folds?[fold.output.key]?.record else { return false }
        return !asc_master_record_confirmed(record, fold.over, level).confirmed
    }

    /// `left` isn't the default output any more and had its time: what it shows counts, and the settings get it (S545).
    /// Where it can't be read it counts as at its level, and its record decides like one from an earlier boot.
    private func finish(_ left: Fold) {
        let key = left.output.key
        // In the fold's own dB, which its row and K go with (S521).
        let now = level(of: left.output).map { AscMasterLevel(position: $0.position, db: left.curve?.db(at: $0.position) ?? $0.db) }
        let level = now ?? left.target.level
        host.keepFold {
            unsaved[key] = nil
            _ = confirm(left, level, now == nil ? nil : boot())
            if now == nil, memory.folds?[key] != nil { undecided.insert(key) }
            let settled = asc_master_settle(left.arrival, true, level)
            if now != nil, settled.settled {
                if arrivalKind(left.output) == UInt32(ASC_MASTER_ARRIVAL_SAME) { keepLast(settled.saved) }
                giveRow(left, settled, level)
                foldPresets(left, true, level)
            }
            save()
        }
    }

    /// Puts `level`, which its output reads, into the record of `fold`; false where that says to wait on.
    private func confirm(_ fold: Fold, _ level: AscMasterLevel, _ boot: MacBoot?) -> Bool {
        guard var kept = memory.folds?[fold.output.key] else { return true }
        kept.record = asc_master_record_confirmed(kept.record, fold.over, level)
        guard kept.record.confirmed else { return false }
        kept.boot = boot
        memory.folds?[fold.output.key] = kept
        return true
    }

    /// K for the output that was the default one last, with the volume it goes with.
    private func keepLast(_ saved: AscSavedMaster) {
        let finite = { (value: Double) in value.isFinite ? value : 0 }   // JSON holds no infinity
        offset = saved.offset
        memory.last?.kDb = finite(saved.offset.k_db)
        memory.last?.anchorDb = finite(saved.offset.anchor_db)
        memory.last?.position = finite(saved.position)
        memory.last?.isUnread = nil
    }

    /// The default output changes before the output showed the fold: its
    /// write is on the way, so it counts as through.
    private func closeFold() {
        guard let fold else { return }
        let now = read()
        if let now, fold.isShown(now) { return shows(fold, now) }
        asked = nil
        settle(fold, fold.target, isOver: false)
        markUnread()
        leftFolds[fold.output.key] = fold
        unsaved[fold.output.key] = fold
    }

    /// The output shows the fold's write, so what was written before it never will.
    private func shows(_ fold: Fold, _ now: Reading) {
        older[fold.output.key] = nil
        settle(fold, now)
    }

    /// The offset, the row and the notice of `fold`, from what the output
    /// shows after its write, nil without one. `isOver`: that ends the wait, so the settings get it all at once (S545).
    private func settle(_ fold: Fold, _ readBack: Reading?, isOver: Bool = true) {
        guard isOver else { return settled(fold, readBack) }
        host.keepFold {
            let key = fold.output.key
            if unsaved.removeValue(forKey: key) != nil, !confirm(fold, (readBack ?? fold.found).level, boot()) {
                memory.folds?[key] = nil   // a 0 the output refused, so no write is on its way
            }
            settled(fold, readBack)
        }
    }

    private func settled(_ fold: Fold, _ readBack: Reading?) {
        self.fold = nil
        let (output, arrival, asked, found, last) = (fold.output, fold.arrival, fold.asked, fold.found, fold.last)
        let level = readBack ?? found
        let settled = asc_master_settle(arrival, readBack != nil, level.level)
        guard settled.settled else {
            reading = nil
            return arriveInApp()
        }
        reading = level
        offset = settled.offset
        held = settled.held
        memory.folded.insert(output.uid)
        memory.fresh = false
        let notice = memory.noticeShown ? nil : self.notice(settled.notice, level, before: found, last)
        if notice != nil { memory.noticeShown = true }
        let foldRows = {
            self.giveRow(fold, settled, level.level)
            self.foldPresets(fold, readBack != nil, level.level)
        }
        // With the old master on the row alone, a kill in between may only fold it once more (S521).
        let isRowFirst = hasTwoReadings && readBack == nil
        if isRowFirst { foldRows() }
        keep(settled.saved, output)
        if !isRowFirst { foldRows() }
        log {
            let db = { (value: Double) in String(format: "%.2f dB", value) }
            var parts = ["found \(db(found.db)) at \(String(format: "%.3f", found.position))"]
            if found.muted { parts.append("muted") }
            if asked.writes {
                parts.append("asked for " + (asked.to_zero ? "position 0" : db(asked.level_db)))
                parts.append(readBack == nil ? "not read back" : "now \(db(level.db))")
            }
            parts.append("K " + db(settled.offset.k_db))
            if settled.has_row { parts.append("row \(Int(self.host.row(output.uid) ?? settled.row))") }
            if settled.held { parts.append("the others held silent") }
            parts.append("notice \(settled.notice)")
            return "[AudioSync] master: the system volume of \(output.uid), arrival \(arrival.arrival): "
                + parts.joined(separator: ", ")
        }
        if let notice { host.notice(notice) }
    }

    private func notice(_ kind: UInt32, _ now: Reading, before found: Reading,
                        _ last: MasterMemory.Last?) -> MasterNotice? {
        switch kind {
        case UInt32(ASC_MASTER_NOTICE_LOWER_NUMBER):
            let before = last?.systemVolume == true ? found.position * 100 : host.inAppMaster()
            let number = now.position * 100
            return number.rounded() == before.rounded() ? nil : .lower(now: number, before: before)
        case UInt32(ASC_MASTER_NOTICE_SILENT): return now.muted ? .muted : .atZero
        default: return nil
        }
    }

    private func arrivalKind(_ output: Output) -> UInt32 {
        guard let last = memory.last else {
            return UInt32(memory.fresh ? ASC_MASTER_ARRIVAL_FRESH_INSTALL : ASC_MASTER_ARRIVAL_UPDATE)
        }
        let same = last.systemVolume && last.output == output.uid && last.source == output.source && last.basis == basis
        return UInt32(same ? ASC_MASTER_ARRIVAL_SAME : ASC_MASTER_ARRIVAL_CHANGED)
    }

    /// The default output has no volume: AudioSync's own master takes over at
    /// the gain the others had, or at 0 when they were silent (S505, S506).
    private func arriveInApp() {
        if let last = memory.last, last.systemVolume {
            let level = asc_master_for_gain(last.gainDb ?? -.infinity)
            if last.silent { host.setInAppUnmute(level) }
            host.setInAppMaster(last.silent ? 0 : level)
        }
        held = memory.last?.silent ?? false
        memory.fresh = false
        remember()
        log { "[AudioSync] master: AudioSync's own at \(Int(self.host.inAppMaster().rounded())), since "
            + "\(self.output?.uid ?? "no default output") has no volume to follow" }
    }

    /// What to write to each volume control: the highest position at or below
    /// `asked`, with the channels at their balance.
    private func lowered(_ asked: AscMasterWrite, from found: Reading, _ device: AudioDeviceID) -> [Double] {
        if asked.to_zero { return controls.volume.map { _ in 0 } }
        var low = 0.0, high = found.position
        if let curve {
            low = max(curve.points[0].position, curve.position(of: asked.level_db - SpeakerCurve.margin))
        } else {
            for _ in 0..<20 {
                let middle = (low + high) / 2
                if let db = db(at: middle, device), db <= asked.level_db { low = middle } else { high = middle }
            }
        }
        return zip(channelLevels(low), found.levels).map(min)   // a channel that rounded to 0 stays there
    }

    /// The dB that counts at `position` of a device whose volume controls read `levels` (S499, S521).
    private func db(of levels: [Double], at position: Double, _ device: AudioDeviceID, _ controls: DeviceVolumeControls,
                    _ curve: SpeakerCurve?) -> Double? {
        if let curve { return curve.db(at: position) }
        guard levels.count > 1 else { return access.readDb(device, controls.volume[0]) }
        return access.db(at: position, device, controls.volume[0]).flatMap { $0.isNaN ? nil : $0 }
    }

    /// The level at `position`; over several channels that is their mean, so one that lands before another never raises it.
    private func db(at position: Double, _ device: AudioDeviceID) -> Double? {
        controls.volume.first.flatMap { access.db(at: position, device, $0) }.flatMap { $0.isNaN ? nil : $0 }
    }

    /// The dB of the lowest whole percent that isn't position 0's; nil when
    /// the device doesn't say, and then nothing may be lowered. With two readings
    /// the lowest logged point, nil where `found` isn't between the points (S521).
    private func lowestDb(_ device: AudioDeviceID, from found: Reading) -> Double? {
        if hasTwoReadings { return curve.flatMap { $0.isLogged(found.position) ? $0.points[0].db : nil } }
        guard let silent = db(at: 0, device) else { return nil }
        for percent in 1...100 {
            if let db = db(at: Double(percent) / 100, device), db > silent + 0.001 { return db }
        }
        return nil
    }

    // MARK: What is kept

    private func save() { host.save(toSave) }

    /// The memory as the settings may have it: a fold its output hasn't shown is left out but for its record (S545).
    var toSave: MasterMemory {
        var saved = memory
        for fold in unsaved.values.sorted(by: { $0.id > $1.id }) {
            if !fold.arrival.folded { saved.folded.remove(fold.output.uid) }
            guard let last = saved.last, last.output == fold.output.uid, last.source == fold.output.source else { continue }
            saved.last = fold.last
            if !last.silent { saved.last?.silent = false }   // the user's move has ended it
            saved.fresh = fold.arrival.arrival == UInt32(ASC_MASTER_ARRIVAL_FRESH_INSTALL)
            saved.noticeShown = fold.noticeShown
        }
        for (key, kept) in saved.folds ?? [:] where !kept.record.confirmed {
            let row = unsaved[key].map(rowToSave) ?? host.row(kept.uid)
            saved.folds?[key]?.record.row = row ?? 0
            saved.folds?[key]?.record.master = forOlderVersions
        }
        return saved
    }

    /// `rows` as the settings may have them (S545).
    func rowsToSave(_ rows: [String: Double]) -> [String: Double] {
        var rows = rows
        for fold in unsaved.values { rows[fold.output.uid] = rowToSave(fold) }
        return rows
    }

    /// The row from before `fold`, moved by as many dB as the user has moved the one shown since.
    private func rowToSave(_ fold: Fold) -> Double? {
        let now = host.row(fold.output.uid)
        guard let given = fold.given, let now else { return now }
        guard now != given.row else { return fold.arrival.has_row ? fold.arrival.row : nil }
        return min(100, now * fold.rowBefore)
    }

    /// The settings don't have a fold yet that has moved a preset's rows; one to 0 moves none.
    var hidesFold: Bool { unsaved.values.contains { !$0.asked.to_zero } }
    /// A record that goes with the rows and the master as saved.
    var hasOpenRecord: Bool { memory.folds?.values.contains { !$0.record.confirmed } == true }

    // MARK: The records of earlier folds (S545)

    /// Outputs the Mac lists. One with a record plays through its own row as well, so its volume may not be back up.
    func listed(_ devices: [(uid: String, device: AudioDeviceID)]) {
        for (uid, device) in devices where undecided.contains(where: { memory.folds?[$0]?.uid == uid }) {
            look(at: Output(uid: uid, device: device, source: access.dataSource(device)))
        }
    }

    /// The app read the volume of an output that isn't the default one.
    func saw(_ uid: String, _ device: AudioDeviceID) {
        guard uid != output?.uid, memory.folds?.values.contains(where: { $0.uid == uid }) == true else { return }
        let other = Output(uid: uid, device: device, source: access.dataSource(device))
        if undecided.contains(other.key) {
            look(at: other)
            return host.changed()   // its gain goes with the level it reads
        }
        if let level = self.level(of: other), sees(other.key, level) { save() }
    }

    private func level(of other: Output) -> AscMasterLevel? {
        if other.isSame(as: output) { return reading?.level }
        guard access.dataSource(other.device) == other.source else { return nil }
        let controls = DeviceVolumeControls.find(on: other.device, access)
        let levels = controls.volume.compactMap { access.read(other.device, DeviceVolumeControl(part: .volume, element: $0)) }
        guard let position = controls.read(other.device, access).volume, let element = controls.volume.first,
              let db = db(of: levels, at: position, other.device, controls, readings(of: other, element).curve),
              position <= 0 || db.isFinite else { return nil }
        return AscMasterLevel(position: position, db: db)
    }

    /// `level` is the last one seen on output `key`; false where its record has it already or doesn't take it.
    private func sees(_ key: String, _ level: AscMasterLevel) -> Bool {
        guard unsaved[key] == nil, !undecided.contains(key), var kept = memory.folds?[key], kept.record.confirmed else { return false }
        guard level.position != kept.record.seen.position else { return false }
        kept.record = asc_master_record_moved(kept.record, level)
        kept.boot = boot()
        memory.folds?[key] = kept
        return true
    }

    private func changed() {
        if let output, let level = reading?.level {
            let key = output.key
            if asksZero.contains(key), var kept = memory.folds?[key] {
                kept.record = asc_master_record_confirmed(kept.record, kept.record.found, level)
                if kept.record.confirmed {   // it shows the 0, or the user moved it
                    kept.boot = boot()
                    memory.folds?[key] = kept
                    asksZero.remove(key)
                    undecided.remove(key)
                    anchored.remove(key)
                    save()
                    if streaming { arrive() }
                }
            }
            look(at: output)
            if sees(key, level) { save() }
        }
        host.changed()
    }

    /// Each level output `other` goes to has to stand for `settleTime` before its record is decided.
    private func look(at other: Output) {
        let key = other.key
        guard undecided.contains(key), !asksZero.contains(key), let level = self.level(of: other),
              looks[key]?.level.position != level.position else { return }
        if firsts[key] == nil {
            firsts[key] = level
            recount(key, other, level)
        }
        looked += 1
        let id = looked
        looks[key] = (level, id)
        after(Self.settleTime) { [weak self] in
            guard let self, self.looks[key]?.id == id else { return }
            self.looks[key] = nil
            guard let now = self.level(of: other) else { return }
            if now.position == level.position { self.decide(other, now) } else { self.look(at: other) }
        }
    }

    /// The levels of a record counted on another dB get the ones that count now, from their positions (S545). Where the
    /// old curve is still known a level under `now` stays as far below it as that one says, if that is further (S521).
    private func recount(_ key: String, _ other: Output, _ now: AscMasterLevel) {
        guard var kept = memory.folds?[key],
              let element = DeviceVolumeControls.find(on: other.device, access).volume.first else { return }
        let readings = self.readings(of: other, element)
        let basis = basisKey(readings.hasTwo, readings.curve)
        guard kept.basis != basis else { return }
        let old = curves.first { $0.curve.key == kept.basis }?.curve
        var record = kept.record
        for level in [\AscMasterRecord.found, \AscMasterRecord.asked, \AscMasterRecord.seen] {
            let position = record[keyPath: level].position
            guard position > 0, let db = db(at: position, other.device, element, readings), db.isFinite else { continue }
            let further = position < now.position ? old.map { now.db + $0.db(at: position) - $0.db(at: now.position) } : nil
            record[keyPath: level].db = min(db, further ?? db)
        }
        if let old, record.asked.position > 0, record.asked.position < record.found.position {
            // Nor does a row get more back than that curve took from the volume.
            let fell = old.db(at: record.found.position) - old.db(at: record.asked.position)
            record.found.db = min(record.found.db, record.asked.db + fell)
        }
        (kept.record, kept.basis) = (record, basis)
        memory.folds?[key] = kept
    }

    /// The dB an output with these `readings` counts as at `position`.
    private func db(at position: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement,
                    _ readings: Readings) -> Double? {
        if let curve = readings.curve { return curve.db(at: position) }
        guard readings.hasTwo, var range = readings.range else { return access.db(at: position, device, element) }
        for _ in 0..<20 {   // the dB it reads there, which only its inverse gives for any position
            let middle = (range.lowerBound + range.upperBound) / 2
            guard let there = access.position(of: middle, device, element) else { return nil }
            range = there <= position ? middle...range.upperBound : range.lowerBound...middle
        }
        return range.lowerBound
    }

    /// Output `other` has read `now` for `settleTime`: what becomes of its record.
    private func decide(_ other: Output, _ now: AscMasterLevel) {
        let key = other.key
        guard undecided.contains(key), var kept = memory.folds?[key] else { return }
        let (record, number, isDefault) = (kept.record, shown, other.isSame(as: output))
        let step = Self.halfStep * 2
        defer { if !undecided.contains(key) { anchored.remove(key) } }
        guard record.confirmed else {
            guard isDefault, streaming, silencing else { return }   // it waits for a stream on it
            let moves = kept.moves.map { AscMasterLevel(position: $0, db: 0) }
            let next = asc_master_record_reads(record, moves, moves.count, now, Self.settleTime, step, false)
            guard next != UInt32(ASC_MASTER_RECORD_WAITS) else { return }
            undecided.remove(key)
            if next == UInt32(ASC_MASTER_RECORD_GOES) {
                memory.folds?[key] = nil
                arrive()
            } else {
                arrive(record, isShown: next == UInt32(ASC_MASTER_RECORD_SETTLES))
            }
            renumbered(from: number)
            return changed()
        }
        var next = asc_master_record_at_launch(record, firsts[key] ?? now, now, Self.settleTime,
                                               MacBoot.code(boot(), since: kept.boot), step, false)
        // Gone before it could be read, it counted as at the level asked for, and it may have rounded that up.
        if next == UInt32(ASC_MASTER_RECORD_KEEPS), kept.boot == nil, now.db > record.seen.db { next = UInt32(ASC_MASTER_RECORD_LOST) }
        kept.record = asc_master_record_moved(record, now)
        kept.boot = boot()
        switch next {
        case UInt32(ASC_MASTER_RECORD_WAITS):
            return
        case UInt32(ASC_MASTER_RECORD_ASKS_AGAIN):
            guard isDefault, streaming, silencing else { return }
            (kept.record, kept.boot) = (record, nil)
            kept.record.found = now
            memory.folds?[key] = kept
            asksZero.insert(key)
            if host.saveFirst(toSave) { _ = write(controls.volume.map { _ in 0 }, other.device) }
            if let shows = read() { reading = shows }
            return changed()
        case UInt32(ASC_MASTER_RECORD_LOST):
            lose(other, record, now, kept)
        default:
            memory.folds?[key] = next == UInt32(ASC_MASTER_RECORD_GOES) ? nil : kept
            undecided.remove(key)
            save()
        }
        if isDefault, streaming { arrive() }
        renumbered(from: number)
        changed()
    }

    /// The Mac lost the volume `record` has of `other` and is back at `now`: its rows take the difference.
    private func lose(_ other: Output, _ record: AscMasterRecord, _ now: AscMasterLevel, _ kept: FoldRecord) {
        let lowered: (Double) -> Double = { asc_master_record_lost_row(record, $0, now) }
        host.keepFold {
            undecided.remove(other.key)
            memory.folds?[other.key] = kept
            if !anchored.contains(other.key), arrivalKind(other) == UInt32(ASC_MASTER_ARRIVAL_SAME) {
                keepLast(asc_master_record_lost_master(record, Self.saved(memory.last), now))
            }
            if let row = host.row(other.uid) { host.setRow(other.uid, lowered(row)) }
            host.foldPresets(other.uid, lowered, lowered)
            save()
        }
    }

    private func remember() {
        guard fold == nil, waiting == nil, output.map({ waitsForRecord($0.key) }) != true else { return }
        if let output, let level = reading?.level { _ = sees(output.key, level) }
        keep(asc_master_saved(master(), Self.saved(memory.last)), output)
    }

    private func keep(_ saved: AscSavedMaster, _ output: Output?) {
        let finite = { (value: Double) in value.isFinite ? value : 0 }   // JSON holds no infinity
        memory.last = MasterMemory.Last(
            kDb: finite(saved.offset.k_db), anchorDb: finite(saved.offset.anchor_db),
            gainDb: saved.gain_db.isFinite ? saved.gain_db : nil, position: finite(saved.position),
            silent: saved.silent, output: output?.uid, source: output?.source, systemVolume: isSystemVolume, basis: basis)
        save()
    }

    static func saved(_ last: MasterMemory.Last?) -> AscSavedMaster {
        AscSavedMaster(offset: AscMasterOffset(k_db: last?.kDb ?? 0, anchor_db: last?.anchorDb ?? 0),
                       gain_db: last?.gainDb ?? -.infinity, position: last?.position ?? 0,
                       silent: last?.silent ?? false)
    }
}

/// What a fold its output hasn't shown changes stays out of these saves (S545).
extension SettingsStore {
    func save(rows: [String: Double], with master: SystemMaster) {
        together {
            save(levels: master.rowsToSave(rows), forKey: Keys.localVolumes)
            if master.hasOpenRecord { save(masterMemory: master.toSave) }
        }
    }

    /// The presets keep the rows from before the fold until it is over, so one saved meanwhile is stored then.
    func save(presets: [SpeakerPreset], with master: SystemMaster) {
        if !master.hidesFold { save(presets: presets) }
    }

    /// AudioSync's own master for older versions.
    func save(number: Double, with master: SystemMaster) {
        guard master.hasOpenRecord else { return save(master: number) }
        together {
            save(master: number)
            save(masterMemory: master.toSave)
        }
    }

    /// The end of a fold: `changes` and what the settings didn't have until then, in one save.
    func keepFold(of master: SystemMaster, rows: () -> [String: Double], presets: () -> [SpeakerPreset], _ changes: () -> Void) {
        together {
            changes()
            save(rows: rows(), with: master)
            save(presets: presets(), with: master)
        }
    }
}

extension CoreAudioDeviceVolumeAccess: SystemVolumeAccess {
    private static func address(_ selector: AudioObjectPropertySelector,
                                _ element: AudioObjectPropertyElement) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeOutput, mElement: element)
    }

    func dataSource(_ device: AudioDeviceID) -> UInt32? { AudioDevices.outputDataSource(of: device) }

    func readDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
        read(0, kAudioDevicePropertyVolumeDecibels, device, element)
    }

    /// Core Audio turns the position passed in into its dB.
    func db(at scalar: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
        read(Float32(scalar), kAudioDevicePropertyVolumeScalarToDecibels, device, element)
    }

    func position(of db: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
        read(Float32(db), kAudioDevicePropertyVolumeDecibelsToScalar, device, element)
    }

    func dbRange(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> ClosedRange<Double>? {
        var address = Self.address(kAudioDevicePropertyVolumeRangeDecibels, element)
        var range = AudioValueRange()
        var size = UInt32(MemoryLayout<AudioValueRange>.size)
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &range) == noErr,
              range.mMinimum <= range.mMaximum else { return nil }
        return range.mMinimum...range.mMaximum
    }

    func kind(_ device: AudioDeviceID) -> (transport: UInt32?, terminal: UInt32?) { AudioDevices.outputKind(of: device) }

    private func read(_ input: Float32, _ selector: AudioObjectPropertySelector, _ device: AudioDeviceID,
                      _ element: AudioObjectPropertyElement) -> Double? {
        var address = Self.address(selector, element)
        var value = input
        var size = UInt32(MemoryLayout<Float32>.size)
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &value) == noErr else { return nil }
        return Double(value)
    }
}
