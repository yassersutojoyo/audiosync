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
    /// The outputs that were the master's and play on beside another, by UID (S529); nil in 0.9.5's.
    var followers: [String: KeptFollower]?
    /// The outputs AudioSync itself muted beside another and that were the default since: until one reads
    /// unmuted or its user mutes it there, that mute isn't its user's (S526); nil in 0.9.5's.
    var ownMutes: Set<String>?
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

        fileprivate var key: String { source.map { "\(uid)/\($0)" } ?? uid }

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
        let last: MasterMemory.Last?
        /// The master position every speaker plays with until then.
        let before: Double
        /// What its output's row became before the output showed the write, and for which level.
        var given: (row: Double, level: AscMasterLevel)?
        /// Its output was unplugged first, which may lose the write.
        var isGone = false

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
            Reading(position: wanted.reduce(0, +) / Double(max(1, wanted.count)),
                    db: asked.to_zero ? -.infinity : asked.level_db, muted: found.muted, levels: wanted)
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
        var save: (MasterMemory) -> Void = { _ in }
        /// A gain, the master or the model may have changed.
        var changed: () -> Void = {}
        var notice: (MasterNotice) -> Void = { _ in }
        /// Local output `uid`'s device; nil when it isn't listed.
        var device: (String) -> AudioDeviceID? = { _ in nil }
        /// Whether local output `uid` plays through AudioSync.
        var plays: (String) -> Bool = { _ in true }
        /// The level of its user's that a start set local output `uid` to and that it may still have to show, 0 to 1 (S456).
        var unshown: (String) -> Double? = { _ in nil }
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
    private var host: Host
    private let followers: MasterFollowers
    /// The output whose volume was the master, from the change of the default output until the others' gain moves over.
    private var leaving: (uid: String, device: AudioDeviceID, own: KeptFollower.Level, showing: [Double]?, ownMute: Bool,
                          quieter: (own: [Double], set: [Double])?, passing: [[Double]]?, db: Double)?
    private let schedule: (@escaping () -> Void) -> Void
    private let after: (Double, @escaping () -> Void) -> Void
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
    static let lateFold = 5.0
    /// Half of a sixteenth, the coarsest step an output rounds to.
    static let halfStep = 0.032
    private var controls = DeviceVolumeControls()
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
    /// The position the user set, 0 to 1, until the output shows it.
    private var asked: Double? { didSet { askedShown = false } }
    /// The output has been at `asked`, give or take its steps.
    private var askedShown = false
    /// The default output was muted while it played beside another and doesn't show it yet: no sound until then (S525).
    private var mutes: Int?
    /// It was written `db` then and doesn't show it yet: until it does AudioSync's gain takes `gainDb` (S525).
    private var cover: (id: Int, db: Double, gainDb: Double, move: Move?)?
    /// A level its user gave it before it was left, and what it may show before that: the others follow it only as it shows.
    private typealias Move = (to: [Double], before: [[Double]])
    /// AudioSync itself muted the default output then, so that mute isn't its user's (S526).
    private var ownMute: Bool {
        get { output.map { followers.ownMutes.contains($0.uid) } ?? false }
        set { if let output { followers.marks(output.uid, ownMute: newValue) } }
    }
    /// The mute the user set in AudioSync, until the output shows it.
    private var askedMute: Bool?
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
         log: @escaping (() -> String) -> Void = { DebugTrace.log($0()) }) {
        self.memory = memory
        self.access = access
        self.host = host
        self.schedule = schedule
        self.after = after
        self.log = log
        offset = AscMasterOffset(k_db: memory.last?.kDb ?? 0, anchor_db: memory.last?.anchorDb ?? 0)
        held = memory.last?.silent ?? false
        followers = MasterFollowers(kept: memory.followers ?? [:], ownMutes: memory.ownMutes ?? [], access: access,
                                    schedule: schedule, after: after, log: log)
        followers.onKept = { [weak self] in
            self?.memory.followers = $0
            self?.memory.ownMutes = $1.isEmpty ? nil : $1
            self?.saveMemory()
        }
        followers.onGain = { [weak self] in self?.host.changed() }
        followers.gainDb = { [weak self] in self?.othersGainDb ?? -.infinity }
        followers.lastGainDb = { [weak self] in self?.memory.last?.gainDb }
        self.host.changed = { [weak self] in
            self?.lowerFollowers()
            host.changed()
        }
    }

    private func saveMemory() { host.save(memory) }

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
        if isDefault, mutes != nil { return 0 }
        if !isDefault, let gain = uid.flatMap(followers.gain) { return asc_master_for_gain(gain) }
        // Passed on as it is, so a master of 100 stays exactly 1.
        guard isSystemVolume else { return held && !isDefault ? 0 : host.inAppMaster() }
        if let fold = fold ?? waiting {
            guard isDefault else { return held || silence != nil ? 0 : others(until: fold) }
            // Its row is ahead of the output, and the user may set it meanwhile.
            guard let given = fold.given, given.row > 0 else { return fold.before }
            return min(100, fold.before * fold.arrival.row / given.row)
        }
        let gains = asc_master_gains(master())
        return VolumeCurve.position(gain: isDefault ? gains.default_output * pow(10, (cover?.gainDb ?? 0) / 20) : gains.others)
    }

    /// AudioSync's own master as the settings keep it for older versions, 0 to 100 (S516): where one
    /// may play the other speakers, once a system volume is the master.
    var forOlderVersions: Double {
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

    // MARK: The outputs that were the master's (S525 to S529)

    /// Each that goes down with the others now, at its own volume.
    var followersOwn: [String: DeviceVolumeReading] { followers.own }

    /// Whether the level of local output `uid` is kept here.
    func keepsLevel(of uid: String) -> Bool { followers.kept[uid] != nil }

    /// Local output `uid` plays, or is about to, on `device`; true when its level is kept here. `found`: the
    /// volume it had before it played.
    func plays(_ uid: String, _ device: AudioDeviceID, found: Double?) -> Bool {
        guard streaming, uid != output?.uid else { return false }
        if !keepsLevel(of: uid) {
            guard memory.folded.contains(uid),
                  followers.adopts(uid, device, found: found, set: host.unshown(uid)) else { return false }
        }
        followers.plays(uid, device)
        return true
    }

    /// Local output `uid` no longer plays, and the system's sound goes to `defaultUID` (S527).
    func givesBack(_ uid: String, _ device: AudioDeviceID, defaultUID: String?) {
        followers.givesBack(uid, device, isDefault: uid == defaultUID)
    }

    private var othersGainDb: Double {
        streaming ? asc_master_position_db(position(for: nil)) : -.infinity
    }

    private func lowerFollowers() {
        guard streaming else { return }
        followers.kept.keys.sorted().filter(host.plays).forEach(followers.lower)
    }

    /// The last output whose volume was the master plays on beside the one now.
    private func lastPlaysOn() {
        let left = leaving
        leaving = nil
        guard let last = memory.last, last.systemVolume, let uid = last.output, uid != output?.uid, !keepsLevel(of: uid) else { return }
        if let left, left.uid == uid {
            followers.leaves(uid, left.device, left.own, showing: left.showing, passing: left.passing, ownMute: left.ownMute,
                             gainDb: last.gainDb, db: left.db)
            if let quieter = left.quieter { followers.keeps(uid, quieter.own, after: quieter.set) }
        } else if let device = host.device(uid), let now = access.reading(device, DeviceVolumeControls.find(on: device, access)) {
            let ownMute = now.muted && followers.ownMutes.contains(uid)
            let own = KeptFollower.Level(levels: now.levels, muted: now.muted && !ownMute)
            followers.leaves(uid, device, own, showing: nil, passing: nil, ownMute: ownMute, gainDb: last.gainDb, db: now.db)
        }
    }

    /// The row of output `uid` takes the way down that its volume didn't (S528).
    private func rowTakes(_ uid: String, _ gainDb: Double) {
        if gainDb < 0, let row = host.row(uid) { host.setRow(uid, asc_master_follower_row(row, gainDb)) }
    }

    /// `next` plays beside no other any more: a level it was written and doesn't show yet counts as there.
    private func isBack(_ next: Output, _ back: MasterFollowers.Back, _ now: Reading?) -> Reading? {
        // Under 5 too: only AudioSync's way down may have taken it to 0 (S493).
        if back.own > 0 { memory.heard[next.key] = back.own * 100 }
        rowTakes(next.uid, back.gainDb)
        guard var now, let unseen = back.unseen else { return now }
        if back.isMove, leftFolds[next.key] != nil { return now }   // its fold goes on
        folds += 1
        let id = folds
        if back.isMove {
            let before = [now.levels] + (sent[next.key] ?? []).dropLast().map(\.to)
            guard unseen.levels != now.levels, unseen.levels.count == now.levels.count,
                  let movedDb = self.db(of: unseen.levels, from: now, next.device) else { return now }
            cover = (id, movedDb, 0, nil)
            cover?.move = (unseen.levels, before)
            covers(now)
            after(Self.lateFold) { [weak self] in self?.giveUp(id) }
            return now
        }
        if unseen.muted, !now.muted {
            now.muted = true
            mutes = id
            after(Self.lateFold) { [weak self] in
                guard let self, self.mutes == id else { return }
                self.mutes = nil
                self.volumeChanged()
            }
        }
        guard unseen.levels.count == now.levels.count, unseen.levels != now.levels || !back.passing.isEmpty else { return now }
        older[next.key] = (id, [now.levels] + back.passing)
        sent[next.key] = [(now.levels, unseen.levels)]
        leftFolds[next.key] = nil   // that write went over its fold
        passed = now.position > 0 ? now : nil
        let position = unseen.levels.reduce(0, +) / Double(max(1, unseen.levels.count))
        let db = access.db(at: position, from: now, next.device, controls) ?? now.db
        cover = (id, db, 0, nil)
        covers(now)
        after(Self.lateFold) { [weak self] in self?.giveUp(id) }
        (now.position, now.db) = (position, db)
        now.levels = unseen.levels
        return now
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
        // One that is the default at the stop or the launch keeps the level it has; one that was away gets its own (S527).
        if !streaming, !sameOutput, let next {
            followers.givesBack(next.uid, next.device, isDefault: output == nil || !followers.isOwed(next.uid))
        }
        let back = streaming ? next.flatMap { followers.returns($0.uid) } : nil   // before its listener is another's
        if !sameOutput {
            leaves()
            asked = nil
            mutes = nil
            cover = nil
            askedMute = nil
            afterSwap = nil
        }
        let found = next.map { DeviceVolumeControls.find(on: $0.device, access) } ?? DeviceVolumeControls()
        if next != output || found != controls {
            stopListening()
            controls = found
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
        var now = read(mutedBefore: sameOutput && wasMuted, arrives: !sameOutput)
        if let next, let back { now = isBack(next, back, now) }
        if now?.muted == false { ownMute = false }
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
        host.changed()
    }

    /// Another output is the default from here: this one keeps the level it has, a write that hasn't shown counted as through.
    private func leaves() {
        // Two of the user's moves may be closer than an output's step.
        let isDue = output.flatMap { sent[$0.key] }?.isEmpty == false
        let unseen = asked.flatMap { askedShown && !isDue ? nil : channelLevels($0) } ?? cover?.move?.to
            ?? (passed == nil ? nil : reading?.levels)
        let wasFolding = fold != nil
        let passing = cover == nil || cover?.move != nil ? nil : output.flatMap { older[$0.key]?.levels }
        let shows = readOutput(reading?.muted == true)
        closeFold()
        guard streaming, isSystemVolume, let output, let reading else { return leaving = nil }
        let levels = wasFolding ? reading.levels : unseen ?? shows?.levels ?? reading.levels
        let isMuted = askedMute ?? (mutes != nil || shows?.muted ?? reading.muted)
        // A start was giving it a quieter one of its user's as a fold still due counted from the level found (S456).
        var quieter: (own: [Double], set: [Double])?
        if let due = leftFolds[output.key], !due.isGone, !due.asked.to_zero, let set = host.unshown(output.uid),
           set < due.found.position, let setDb = db(at: set, output.device) {
            let own = access.position(atMost: setDb + due.target.db - due.found.db, under: set, output.device, controls)
            quieter = (channelLevels(own), channelLevels(set))
        }
        leaving = (output.uid, output.device, KeptFollower.Level(levels: levels, muted: isMuted && !ownMute),
                   shows.flatMap { $0.levels == levels ? nil : $0.levels }, isMuted && ownMute, quieter,
                   passing?.filter { $0 != shows?.levels }, reading.db)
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
        host.save(memory)
        host.changed()
    }

    /// The user moved the master or unmuted.
    private func endHold() {
        held = false
        fold?.arrival.saved.silent = false
        // During a fold `last` is what a crash goes on from.
        guard streaming && fold != nil || (!streaming || waiting != nil) && reading?.isSilent == false,
              memory.last?.silent == true, memory.last?.gainDb != nil else { return }
        memory.last?.silent = false
        host.save(memory)
    }

    /// Nothing streams, and the output the silence was kept for is back at
    /// another level, so the user moved it meanwhile (S506).
    private func releaseIfMoved() {
        guard !streaming, let output, let reading, let last = memory.last, last.silent,
              arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME),
              abs(last.position - reading.position) > 1e-4 else { return }
        let isOwn = leftFolds[output.key]?.isShown(reading)
            ?? (last.isUnread == true && abs(last.position - reading.position) < Self.halfStep)
        guard isOwn else { return endHold() }
        memory.last?.position = reading.position   // AudioSync's own fold, not a move
        memory.last?.isUnread = nil
        host.save(memory)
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
        followers.restarted()
    }

    /// A session starts with the default output `now`, whose own sound it has
    /// `silenced` or, with no speaker on, leaves playing.
    func start(_ now: Output?, silenced: Bool = true) {
        follow(now)
        streaming = true
        if let output { _ = followers.returns(output.uid) }   // at rest it kept its level, for where another would be the default
        silencing = silenced
        beforeSwap = nil
        let number = shown
        arrive()
        renumbered(from: number)
        host.changed()
    }

    /// The session silences the default output's own sound from now on, or lets it play again.
    func silences(_ on: Bool) {
        guard on != silencing else { return }
        silencing = on
        let number = shown
        if on, waiting != nil { arrive() }
        renumbered(from: number)
        host.changed()
    }

    /// Whether a speaker that is on can be heard, or is about to be: from then on the Mac's volume counts for it (S502).
    func joins(_ speaker: Bool) {
        if !speaker || waiting == nil { turnedFrom = nil } else if turnedFrom == nil { turnedFrom = reading?.level }
    }

    /// Nothing is written: the default output keeps the level it has (S494).
    func stop() {
        if streaming {
            let known = memory.last?.gainDb
            volumeChanged()   // the user's last move may not have been told yet (S506)
            keepAsked(over: known)
        }
        if let waiting = fold {
            // It keeps waiting, but a quit from here on must not fold again.
            let now = reading
            settle(waiting, waiting.target)
            markUnread()
            fold = waiting
            reading = now
            reading = read() ?? now
        }
        streaming = false
        followers.stops()
        waiting = nil
        turnedFrom = nil
        afterSwap = nil
        after(LocalVolumeMemory.putBackAfterS) { [weak self] in
            guard let self, !self.streaming else { return }
            self.followers.givesBackAll(but: self.output?.uid)
        }
    }

    /// Output `old` is listed under the new UID `new` (S384). It stays the last
    /// default output under `old`: the new port's level isn't the user's (S506).
    func moved(_ old: String, to new: String) {
        guard memory.folded.remove(old) != nil || memory.last?.output == old else { return }
        memory.folded.insert(new)
        if let level = memory.heard.removeValue(forKey: old) { memory.heard[new] = level }
        if let levels = memory.balances.removeValue(forKey: old) { memory.balances[new] = levels }
        followers.moved(old, to: new)
        host.save(memory)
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
        if isAsked(now), !awaitsOther(than: now.levels) { askedShown = true }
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
                return host.changed()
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
                return host.changed()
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
        host.changed()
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
        host.save(memory)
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
        host.save(memory)
    }

    /// What the output shows; a level from before its fold leaves the one that counts.
    /// `mutedBefore`: what counts while the mute doesn't answer.
    private func read(mutedBefore: Bool = false, arrives: Bool = false) -> Reading? {
        guard var now = readOutput(mutedBefore) else { return nil }
        if now.muted == askedMute { askedMute = nil }
        if mutes != nil {
            if now.muted { mutes = nil } else { now.muted = true }
        }
        if !now.muted, !arrives { ownMute = false }
        guard !arrives, let reading, isOlder(now.levels, than: reading.levels) else {
            passed = nil
            if let cover, !awaitsMove(now) {
                self.cover = nil
                if cover.move == nil { counts(now, cover.db) }
                schedule { [weak self] in self?.host.changed() }
            }
            return now
        }
        passed = now.position > 0 ? now : nil
        if let gainDb = cover?.gainDb {
            covers(now)
            if cover?.gainDb != gainDb { schedule { [weak self] in self?.host.changed() } }
        }
        (now.position, now.db, now.levels) = (reading.position, reading.db, reading.levels)
        return now
    }

    /// The output shows `now` before the level `cover` is for: AudioSync's gain takes what is missing, and what a
    /// louder one that may still pass would add (S525).
    private func covers(_ now: Reading) {
        guard let cover, let output, var levels = cover.move?.before ?? older[output.key]?.levels else { return }
        // Writes show in order, so none before this one passes any more.
        let offs = levels.map { MasterFollowers.apart($0, now.levels) }
        if let at = offs.indices.min(by: { offs[$0] < offs[$1] }) { levels.removeFirst(at) }
        if cover.move == nil { older[output.key]?.levels = levels } else { self.cover?.move?.before = levels }
        let loudestDb = levels.compactMap { self.db(of: $0, from: now, output.device) }.reduce(now.db, max)
        self.cover?.gainDb = asc_master_follower_gain(cover.db, loudestDb, false, 0)
    }

    private func db(of levels: [Double], from read: Reading, _ device: AudioDeviceID) -> Double? {
        access.db(at: levels.reduce(0, +) / Double(max(1, levels.count)), from: read, device, controls)
    }

    /// The user's move from before the output was left doesn't show yet.
    private func awaitsMove(_ now: Reading) -> Bool {
        guard let move = cover?.move, let off = move.before.map({ MasterFollowers.apart($0, now.levels) }).min(),
              off < Self.halfStep, off < MasterFollowers.apart(move.to, now.levels) else { return false }
        covers(now)
        return true
    }

    /// The level that counted as there at `db` shows as `now`: whatever dB it reads, no other speaker moves (S506),
    /// and what it reads louder goes to its row (S528).
    private func counts(_ now: Reading, _ db: Double) {
        guard let output, older[output.key] != nil, let reading, now.levels.count == reading.levels.count,   // else `giveUp` counts it
              zip(now.levels, reading.levels).allSatisfy({ abs($0 - $1) < Self.halfStep }) else { return }
        goOn(from: now)
        self.reading?.db = now.db
        rowTakes(output.uid, asc_master_follower_gain(db, now.db, false, 0))
        if streaming { remember() }
    }

    private func readOutput(_ mutedBefore: Bool) -> Reading? {
        output.flatMap { access.reading($0.device, controls, mutedBefore: mutedBefore) }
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
            if wrote {
                askedMute = true
                ownMute = false
            }
        } else {
            if source == .mute, level == 0, asc_master_unmute_keeps(now.position * 100, true) { heard(now.position * 100) }
            let levels = channelLevels(level / 100)
            asked = levels.reduce(0, +) / Double(max(1, levels.count))
            // The level goes first so the unmute never plays the old one; a refused level keeps the mute.
            if write(levels, device) { wrote = true } else { asked = nil }
            if wrote, let move = cover?.move {
                cover?.db = self.db(of: levels, from: now, device) ?? now.db
                cover?.move = (levels, move.before + [move.to])
            }
            // A fold not shown yet gives way: every speaker moves from the level it found (S502).
            // After an old master of 0 it stays, and keeps the level found silent until the output leaves it.
            if wrote, let fold, !fold.asked.to_zero {
                settle(fold, fold.found)
                if reading != nil, now.levels != fold.found.levels { (reading, epoch) = (now, epoch + 1) }
            }
            if wrote, now.muted, level > 0, write(mute: false, device) { askedMute = false }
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
        host.save(memory)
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
        let wrote = write(mute: false, device)
        if wrote { askedMute = false }
        wroteByUser(now, endsHold: wrote)
    }

    private func heard(_ level: Double) {
        guard let output else { return }
        memory.heard[output.key] = level
        memory.lastHeard = level
    }

    private func wroteByUser(_ before: Reading, endsHold: Bool) {
        mutes = nil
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
                self.host.changed()
            }
        }
        if streaming { remember() }
        host.changed()
    }

    private func isAsked(_ now: Reading) -> Bool { asked.map { abs($0 - now.position) < Self.halfStep } ?? false }

    /// An older write to another level than `levels` may still show, so they can be from before it.
    private func awaitsOther(than levels: [Double]) -> Bool {
        guard let output, let writes = sent[output.key] else { return false }
        return writes.contains { write in zip(write.to, levels).contains { abs($0 - $1) >= Self.halfStep } }
    }

    /// `known`: the volume before what shows now.
    private func noteShown(after known: [Double]) {
        noteSent(after: known)
        guard let reading, isAsked(reading), !awaitsOther(than: reading.levels) else { return }
        askedShown = true
        if let asked, abs(asked - reading.position) < 0.005 { self.asked = nil }
    }

    private func noteSent(after known: [Double]) {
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
        lowerFollowers()
    }

    // MARK: Starts and changes of the default output

    /// `output` as a start takes it when it reads `found`.
    private func arrival(of output: Output, _ found: Reading, _ last: MasterMemory.Last?) -> AscMasterArrival {
        let row = host.row(output.uid)
        return AscMasterArrival(
            arrival: arrivalKind(output), old_master: host.inAppMaster(), saved: Self.saved(last),
            found: found.level, muted: found.muted, lowest_db: lowestDb(output.device) ?? found.db,
            folded: memory.folded.contains(output.uid), has_row: row != nil, row: row ?? 0, fell_db: turnedDownDb)
    }

    /// Whether the presets lose the old master once a session starts, asked before a recall takes their rows (S516).
    var losesOldMaster: Bool {
        guard let output, let found = reading else { return false }
        let now = arrival(of: output, found, memory.last)
        return asc_master_loses_old(now, false, found.level) && !asc_master_lower(now).to_zero
    }

    /// The fold, K and what the others keep, for the default output now.
    private func arrive() {
        guard fold == nil else { return }   // it waits on, across a stop and a start
        lastPlaysOn()
        waiting = nil
        defer { if waiting == nil { turnedFrom = nil } }
        guard let output, let found = reading else { return arriveInApp() }
        // The fold of an output left and back again may still be on its way.
        let left = leftFolds.removeValue(forKey: output.key).flatMap { !$0.isGone && $0.isShown(found) ? nil : $0 }
        let isSame = arrivalKind(output) == UInt32(ASC_MASTER_ARRIVAL_SAME)
        let last = left != nil && isSame ? left?.last : memory.last
        var arrival = self.arrival(of: output, found, last)
        if let left, isSame {
            arrival = left.arrival
        } else if let left {
            (arrival.found, arrival.folded) = (left.arrival.found, left.arrival.folded)
            (arrival.has_row, arrival.row) = (left.arrival.has_row, left.arrival.row)
        }
        let asked = left?.asked ?? asc_master_lower(arrival)
        let wanted = left?.wanted ?? (asked.writes ? lowered(asked, from: found, output.device) : [])
        let update = arrival.arrival == UInt32(ASC_MASTER_ARRIVAL_UPDATE)
        let before = update ? host.inAppMaster() : asc_master_for_gain(last?.gainDb ?? -.infinity)
        folds += 1
        let arriving = Fold(id: folds, output: output, arrival: arrival, asked: asked, wanted: wanted,
                            found: left?.found ?? found, last: last, before: before, given: left?.given)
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

    /// The write is on its way, so AudioSync killed from here on must not fold again.
    private func keepAsThrough(_ fold: Fold) {
        let settled = asc_master_settle(fold.arrival, true, fold.target.level)
        guard settled.settled else { return }
        memory.folded.insert(fold.output.uid)
        memory.fresh = false
        keep(settled.saved, fold.output)
        markUnread()
        if settled.has_row { self.fold?.given = (settled.row, fold.target.level) }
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
        host.save(memory)
    }

    /// The output had its time: what it shows now counts.
    private func giveUp(_ id: Int) {
        leftFolds = leftFolds.filter { $0.value.id != id || $0.value.isGone }
        if self.cover?.id == id, self.cover?.move != nil, let now = read(), let due = self.cover, let output {
            self.cover = nil
            rowTakes(output.uid, asc_master_follower_gain(due.db, now.db, false, 0))
            return host.changed()
        }
        let olds = older.count
        older = older.filter { $0.value.fold != id }
        sent = sent.filter { written[$0.key] != nil || older[$0.key] != nil }
        let number = shown
        let cover = self.cover
        if let fold, fold.id == id {
            settle(fold, read() ?? reading)
        } else if older.count < olds, let now = read(), now.levels != reading?.levels {
            if now.position > 0 { goOn(from: now) }
            if let cover, cover.id == id, let output { rowTakes(output.uid, asc_master_follower_gain(cover.db, now.db, false, 0)) }
            reading = now
            if streaming { remember() }
        } else {
            return
        }
        renumbered(from: number)
        host.changed()
    }

    /// The default output changes before the output showed the fold: its
    /// write is on the way, so it counts as through, and as lost with an
    /// output that was unplugged.
    private func closeFold() {
        guard var fold else { return }
        let now = read()
        if let now, fold.isShown(now) { return shows(fold, now) }
        asked = nil
        fold.isGone = now == nil && !fold.asked.to_zero
        let level = fold.isGone ? fold.found : fold.target
        settle(fold, level)
        markUnread()
        let settled = asc_master_settle(fold.arrival, true, level.level)
        if settled.has_row { fold.given = (settled.row, level.level) }
        leftFolds[fold.output.key] = fold
    }

    /// The output shows the fold's write, so what was written before it never will.
    private func shows(_ fold: Fold, _ now: Reading) {
        older[fold.output.key] = nil
        settle(fold, now)
    }

    /// The offset, the row and the notice of `fold`, from what the output
    /// shows after its write, nil without one.
    private func settle(_ fold: Fold, _ readBack: Reading?) {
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
        keep(settled.saved, output)
        giveRow(fold, settled, level.level)
        foldPresets(fold, readBack != nil, level.level)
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
        let same = last.systemVolume && last.output == output.uid && last.source == output.source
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
        let position = access.position(atMost: asked.level_db, under: found.position, device, controls)
        return zip(channelLevels(position), found.levels).map(min)   // a channel that rounded to 0 stays there
    }

    private func db(at position: Double, _ device: AudioDeviceID) -> Double? { access.db(at: position, device, controls) }

    /// The dB of the lowest whole percent that isn't position 0's; nil when
    /// the device doesn't say, and then nothing may be lowered.
    private func lowestDb(_ device: AudioDeviceID) -> Double? {
        guard let silent = db(at: 0, device) else { return nil }
        for percent in 1...100 {
            if let db = db(at: Double(percent) / 100, device), db > silent + 0.001 { return db }
        }
        return nil
    }

    // MARK: What is kept

    private func remember() {
        guard fold == nil, waiting == nil else { return }
        keep(asc_master_saved(master(), Self.saved(memory.last)), output)
    }

    /// Where the output doesn't show the level asked for last yet, the others go on from the quieter of it
    /// and the last one shown (S506). A 0 has no gain, so there `known` from before the stop's read counts.
    private func keepAsked(over known: Double?) {
        guard fold == nil, waiting == nil, let asked, !askedShown, let device = output?.device else { return }
        guard asked > 0 else {
            let gain = [known, memory.last?.gainDb].compactMap { $0 }.min()
            memory.last?.gainDb = gain
            memory.last?.silent = true
            return host.save(memory)
        }
        guard let askedDb = db(at: asked, device) else { return }
        var last = master()
        last.level = AscMasterLevel(position: asked, db: askedDb)
        let shown = memory.last?.gainDb ?? .infinity
        let gain = min(shown, asc_master_saved(last, Self.saved(memory.last)).gain_db)
        guard gain.isFinite else { return }
        memory.last?.gainDb = gain
        host.save(memory)
    }

    private func keep(_ saved: AscSavedMaster, _ output: Output?) {
        let finite = { (value: Double) in value.isFinite ? value : 0 }   // JSON holds no infinity
        memory.last = MasterMemory.Last(
            kDb: finite(saved.offset.k_db), anchorDb: finite(saved.offset.anchor_db),
            gainDb: saved.gain_db.isFinite ? saved.gain_db : nil, position: finite(saved.position),
            silent: saved.silent, output: output?.uid, source: output?.source, systemVolume: isSystemVolume)
        host.save(memory)
    }

    static func saved(_ last: MasterMemory.Last?) -> AscSavedMaster {
        AscSavedMaster(offset: AscMasterOffset(k_db: last?.kDb ?? 0, anchor_db: last?.anchorDb ?? 0),
                       gain_db: last?.gainDb ?? -.infinity, position: last?.position ?? 0,
                       silent: last?.silent ?? false)
    }
}

extension SystemVolumeAccess {
    /// `mutedBefore`: what counts while the mute doesn't answer.
    func reading(_ device: AudioDeviceID, _ controls: DeviceVolumeControls, mutedBefore: Bool = false) -> SystemMaster.Reading? {
        guard !controls.volume.isEmpty else { return nil }
        let volume = controls.read(device, self)
        let levels = controls.volume.compactMap { read(device, DeviceVolumeControl(part: .volume, element: $0)) }
        guard let position = volume.volume, let db = levels.count > 1 ? db(at: position, device, controls) : readDb(device, controls.volume[0]),
              position <= 0 || db.isFinite else { return nil }
        return SystemMaster.Reading(position: position, db: db, muted: volume.muted ?? (mutedBefore && !controls.mute.isEmpty),
                                    levels: levels)
    }

    /// The level at `position`; over several channels that is their mean, so one that lands before another never raises it.
    func db(at position: Double, _ device: AudioDeviceID, _ controls: DeviceVolumeControls) -> Double? {
        controls.volume.first.flatMap { db(at: position, device, $0) }.flatMap { $0.isNaN ? nil : $0 }
    }

    /// What an output reads at each position, going by the `db` it reads at `position`. A device may tell another dB for
    /// a position than it reads there: both run between the same ends, one as a power of the other (S525).
    func curve(through position: Double, _ db: Double, _ device: AudioDeviceID,
               _ controls: DeviceVolumeControls) -> (Double) -> Double? {
        let told = { self.db(at: $0, device, controls) }
        guard let here = told(position), here != db, let least = told(0), let most = told(1), least.isFinite, most > least else {
            return told
        }
        let share = { (level: Double) -> Double in max(0, (level - least) / (most - least)) }
        let power = log(share(db)) / log(share(here))
        guard power.isFinite, power > 0 else { return told }
        return { told($0).map { least + (most - least) * pow(share($0), power) } }
    }

    /// What an output that reads `now` reads at `position`.
    func db(at position: Double, from now: SystemMaster.Reading?, _ device: AudioDeviceID,
            _ controls: DeviceVolumeControls) -> Double? {
        now.flatMap { curve(through: $0.position, $0.db, device, controls)(position) }
    }

    /// The highest position under `top` whose level is at or below `asked` dB.
    func position(atMost asked: Double, under top: Double, _ device: AudioDeviceID, _ controls: DeviceVolumeControls) -> Double {
        position(atMost: asked, under: top) { db(at: $0, device, controls) }
    }

    func position(atMost asked: Double, under top: Double, _ curve: (Double) -> Double?) -> Double {
        var low = 0.0, high = top
        for _ in 0..<20 {
            let middle = (low + high) / 2
            if let db = curve(middle), db <= asked { low = middle } else { high = middle }
        }
        return low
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

    private func read(_ input: Float32, _ selector: AudioObjectPropertySelector, _ device: AudioDeviceID,
                      _ element: AudioObjectPropertyElement) -> Double? {
        var address = Self.address(selector, element)
        var value = input
        var size = UInt32(MemoryLayout<Float32>.size)
        guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &value) == noErr else { return nil }
        return Double(value)
    }
}
