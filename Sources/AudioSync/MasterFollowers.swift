import CAudioSyncCore
import CoreAudio
import Foundation

/// What is kept of an output that was the master's and plays on beside another
/// default output (S529).
struct KeptFollower: Codable, Equatable {
    struct Level: Codable, Equatable {
        /// Each volume control's own position, in `DeviceVolumeControls.volume`'s order.
        var levels: [Double]
        var muted: Bool

        fileprivate var position: Double { levels.reduce(0, +) / Double(max(1, levels.count)) }
    }

    /// The volume and mute its user has it at.
    var own: Level
    /// The other speakers' gain then; nil while none was known.
    var gainDb: Double?
    /// The levels a stop gives back instead, where it had others before it played or a start was setting others.
    var found: [Double]?
    /// What AudioSync left it at, until it has its own back.
    var wrote: Level?

    fileprivate var home: Level { Level(levels: found ?? own.levels, muted: own.muted) }
    fileprivate var reads: Level { wrote ?? home }

    fileprivate var isMutedByAudioSync: Bool { reads.muted && !own.muted }

    fileprivate mutating func leaves(_ level: Level) { wrote = level == home ? nil : level }
}

/// The outputs that were the master's and play on beside another default
/// output (S525 to S529): each goes down with the others in its own macOS
/// volume and gets its level back when it stops. The core decides how far.
/// Main thread.
final class MasterFollowers {
    private struct Asked: Equatable {
        var db: Double
        /// Silent with the master.
        var silent: Bool
    }

    private struct Following {
        let device: AudioDeviceID
        let controls: DeviceVolumeControls
        var ownDb: Double
        var readsDb: Double
        /// nil while its volume doesn't answer.
        var asked: Asked?
        /// Its writes until it shows the last one, and the levels it had before that one.
        var sent: [KeptFollower.Level] = []
        /// How many of them it has shown and gone past.
        var passed = 0
        var from: [Double] = []
        var fromMute = false
        var write = 0
        /// AudioSync wrote to it since it was left.
        var wentDown = false
        /// What AudioSync's gain takes of the way down (S528).
        var gainDb: Double
        var muteRefused = false
        var isListening = false
    }

    private(set) var kept: [String: KeptFollower] {
        didSet { if kept != oldValue { onKept(kept, ownMutes) } }
    }
    /// The outputs that have a mute of AudioSync's from beside another and were the default since (S526).
    private(set) var ownMutes: Set<String> {
        didSet { if ownMutes != oldValue { onKept(kept, ownMutes) } }
    }
    var onKept: ([String: KeptFollower], Set<String>) -> Void = { _, _ in }
    /// An output's gain changed on its own.
    var onGain: () -> Void = {}
    /// The other speakers' gain now, in dB; -infinity while they are silent or nothing streams.
    var gainDb: () -> Double = { -.infinity }
    /// Their gain at the last position above 0.
    var lastGainDb: () -> Double? = { nil }

    private var following: [String: Following] = [:]
    /// The levels a start was setting outputs that were left before their fold showed, by where each last stood:
    /// what a stop gives them (S527).
    private var homes: [String: (at: [Double], home: [Double])] = [:]
    private var writes = 0
    private var writing = false
    private let access: SystemVolumeAccess
    private let schedule: (@escaping () -> Void) -> Void
    private let after: (Double, @escaping () -> Void) -> Void
    private let log: (() -> String) -> Void

    init(kept: [String: KeptFollower], ownMutes: Set<String>, access: SystemVolumeAccess,
         schedule: @escaping (@escaping () -> Void) -> Void, after: @escaping (Double, @escaping () -> Void) -> Void,
         log: @escaping (() -> String) -> Void) {
        self.kept = kept
        self.ownMutes = ownMutes
        self.access = access
        self.schedule = schedule
        self.after = after
        self.log = log
    }

    /// The outputs that go down with the others now, each at its own volume.
    var own: [String: DeviceVolumeReading] {
        kept.filter { following[$0.key]?.isListening == true }
            .mapValues { DeviceVolumeReading(volume: $0.own.position, muted: $0.own.muted) }
    }

    /// What AudioSync's gain takes from output `uid` for the master, in dB; nil for one that isn't here.
    func gain(of uid: String) -> Double? {
        guard let now = following[uid], now.isListening else { return nil }
        return now.asked?.silent == true ? -.infinity : now.gainDb
    }

    /// Output `old` is listed under the new UID `new` (S384).
    func moved(_ old: String, to new: String) {
        stopListening(old)
        if let last = following.removeValue(forKey: old) { following[new] = last }
        if let home = homes.removeValue(forKey: old) { homes[new] = home }
        if ownMutes.contains(old) {
            marks(new, ownMute: true)
            marks(old, ownMute: false)
        }
        guard let level = kept[old] else { return }
        kept[new] = level
        kept[old] = nil
    }

    func marks(_ uid: String, ownMute: Bool) {
        if ownMute { ownMutes.insert(uid) } else { ownMutes.remove(uid) }
    }

    // MARK: Which outputs

    /// Output `uid` was the master's at `own` and another is the default now. `showing`: what it still
    /// shows of the time before AudioSync wrote that, and `passing` what it may show in between where that was
    /// beside another; `ownMute`: AudioSync muted it, not its user; `db`: what it read last, for one that is gone.
    func leaves(_ uid: String, _ device: AudioDeviceID, _ own: KeptFollower.Level, showing: [Double]?, passing: [[Double]]?,
                ownMute: Bool, gainDb: Double?, db: Double) {
        let reads = KeptFollower.Level(levels: own.levels, muted: own.muted || ownMute)
        if let home = homes[uid], !Self.isNear(home.at, own.levels, Self.rounding) { homes[uid] = nil }
        var last = KeptFollower(own: own, gainDb: gainDb, found: homes[uid]?.home)
        last.leaves(reads)
        kept[uid] = last
        marks(uid, ownMute: false)
        let controls = DeviceVolumeControls.find(on: device, access)
        let read = access.reading(device, controls)
        let ownDb = access.db(at: own.position, from: read, device, controls) ?? db
        let readsDb = read?.db ?? ownDb
        // Until it shows, AudioSync's gain takes the difference.
        var now = Following(device: device, controls: controls, ownDb: ownDb, readsDb: readsDb,
                            asked: ownMute ? nil : Asked(db: ownDb, silent: false),   // nil: that mute may have to go
                            gainDb: asc_master_follower_gain(ownDb, readsDb, false, 0))
        if let passing {
            now.sent = passing.map { KeptFollower.Level(levels: $0, muted: reads.muted) }
            now.wentDown = true
        }
        if showing != nil || !now.sent.isEmpty { sends(&now, uid, reads, over: showing ?? own.levels) }
        following[uid] = now
        listen(uid)
    }

    /// The output that just left is its user's at `levels`, which `lower` writes to it, and may show `set`
    /// before what it left at.
    func keeps(_ uid: String, _ levels: [Double], after set: [Double]) {
        guard var last = kept[uid], var now = following[uid] else { return }
        let reads = last.reads
        (last.own.levels, last.found) = (levels, set)
        homes[uid] = (at: levels, home: set)
        last.leaves(reads)
        now.sent.insert(KeptFollower.Level(levels: set, muted: reads.muted), at: 0)
        now.ownDb = access.db(at: last.own.position, from: access.reading(now.device, now.controls), now.device, now.controls)
            ?? now.ownDb
        now.gainDb = asc_master_follower_gain(now.ownDb, now.readsDb, false, 0)
        now.asked = nil
        following[uid] = now
        kept[uid] = last
    }

    /// Output `uid` is about to play, on `device`.
    func plays(_ uid: String, _ device: AudioDeviceID) {
        guard let kept = kept[uid] else { return }
        let last = following[uid]
        if last?.device != device || last?.isListening != true {
            stopListening(uid)
            let controls = DeviceVolumeControls.find(on: device, access)
            let read = access.reading(device, controls)
            let ownDb = access.db(at: kept.own.position, from: read, device, controls) ?? last?.ownDb ?? 0
            var now = Following(device: device, controls: controls, ownDb: ownDb, readsDb: read?.db ?? ownDb, gainDb: -.infinity)
            if let last {
                (now.sent, now.passed, now.from, now.fromMute) = (last.sent, last.passed, last.from, last.fromMute)
                (now.write, now.wentDown) = (last.write, last.wentDown)
            }
            following[uid] = now
            listen(uid)
            if ownMutes.contains(uid) {
                self.kept[uid]?.leaves(KeptFollower.Level(levels: kept.home.levels, muted: true))
                marks(uid, ownMute: false)
            }
            // Back from an unplug it may read anything; else its user may have set it since it last played.
            if last == nil, let read { take(uid, read) }
        }
        lower(uid)
    }

    /// Output `uid`, folded by a version that kept no level for it, plays from the one it has now, or the one a
    /// start `set` that it doesn't show yet (S529); `found`: the one a stop gives back.
    func adopts(_ uid: String, _ device: AudioDeviceID, found: Double?, set: Double?) -> Bool {
        let controls = DeviceVolumeControls.find(on: device, access)
        guard let read = access.reading(device, controls) else { return false }
        let levels = { (to: Double?) -> [Double]? in
            guard let to, read.position > 0, abs(to - read.position) > Self.rounding else { return nil }
            return read.levels.map { min(1, $0 * to / read.position) }
        }
        let own = KeptFollower.Level(levels: levels(set) ?? read.levels, muted: read.muted)
        var kept = KeptFollower(own: own, found: levels(found) ?? (own.levels == read.levels ? nil : read.levels))
        kept.leaves(own)
        self.kept[uid] = kept
        if own.levels != read.levels {
            var now = Following(device: device, controls: controls, ownDb: read.db, readsDb: read.db, gainDb: -.infinity)
            sends(&now, uid, own, over: read.levels, muted: read.muted)
            following[uid] = now
        }
        return true
    }

    /// Output `uid` is the default again: its volume as it stands is the master, and nothing is written to
    /// it. `own` is the level its user gave it last, 0 where it didn't play; `gainDb` what its volume didn't
    /// take; `unseen` the level it was written beside the other and doesn't show yet, `passing` those it may
    /// show before that one.
    func returns(_ uid: String) -> Back? {
        guard let kept = kept[uid] else { return nil }
        stopListening(uid)
        self.kept[uid] = nil
        if kept.isMutedByAudioSync { marks(uid, ownMute: true) }
        if kept.found == nil { homes[uid] = nil } else { homes[uid]?.at = kept.reads.levels }
        guard let last = following.removeValue(forKey: uid) else { return Back() }
        let waits = !last.sent.isEmpty
        let read = waits ? access.reading(last.device, last.controls) : nil
        let toDb = access.db(at: kept.reads.position, from: read, last.device, last.controls) ?? last.readsDb
        var back = Back(own: last.asked == nil ? 0 : kept.own.position)
        if let asked = last.asked, !asked.silent || last.muteRefused {
            // Its row takes what its volume leaves over, not a silence only AudioSync's gain gave.
            let leftDb = asc_master_follower_gain(asked.db, toDb, false, 0)
            back.gainDb = leftDb.isFinite ? leftDb : 0
        }
        guard waits else { return back }
        back.unseen = kept.reads
        back.isMove = !last.wentDown
        back.passing = last.sent.dropFirst(last.passed).dropLast().map(\.levels)
        return back
    }

    /// See `returns`.
    struct Back {
        var own = 0.0, gainDb = 0.0
        var unseen: KeptFollower.Level?
        /// `unseen` is from before it was left: its user's move, or its fold's.
        var isMove = false
        var passing: [[Double]] = []
    }

    /// A stop: what the default output plays at is its own level from there (S527).
    func stops() { homes = homes.filter { kept[$0.key] != nil } }

    /// Whether output `uid` was away when the others got their level back at a stop, and still waits for its own.
    func isOwed(_ uid: String) -> Bool { kept[uid]?.wrote != nil && following[uid]?.isListening != true }

    /// Output `uid` no longer plays through AudioSync, so it gets its own level and mute back; not one that
    /// `isDefault`, where the original sound goes: it keeps the volume it plays at, and a mute of AudioSync's
    /// stays AudioSync's (S527).
    func givesBack(_ uid: String, _ device: AudioDeviceID, isDefault: Bool) {
        guard var kept = kept[uid] else { return }
        stopListening(uid)
        let last = following.removeValue(forKey: uid)
        if isDefault {
            let ownMute = kept.isMutedByAudioSync
            if kept.wrote != nil { (kept.own, kept.gainDb, kept.found) = (kept.reads, lastGainDb(), nil) }
            if ownMute { kept.own.muted = false }
            kept.wrote = nil
            self.kept[uid] = kept
            if ownMute { marks(uid, ownMute: true) }
            return
        }
        let waits = last?.sent.isEmpty == false
        guard kept.wrote != nil else { return }
        let controls = DeviceVolumeControls.find(on: device, access)
        guard let read = access.reading(device, controls) else { return }
        if !waits { kept.takes(read, gainDb: lastGainDb()) }
        let home = kept.home
        writing = true
        var done = !waits && Self.isNear(read.levels, home.levels, Self.rounding) || write(home.levels, device, controls)
        // After the level, so an unmute never plays the old one.
        if done, waits || read.muted != home.muted { done = write(mute: home.muted, device, controls) }
        writing = false
        kept.wrote = nil
        self.kept[uid] = kept
        if done, let now = access.reading(device, controls), !Self.isNear(now.levels, home.levels, Self.rounding) {
            var back = Following(device: device, controls: controls, ownDb: now.db, readsDb: now.db, gainDb: -.infinity)
            sends(&back, uid, home, over: now.levels, muted: now.muted)
            following[uid] = back
        }
        log { "[AudioSync] master: \(uid) back at \(Int((home.position * 100).rounded()))% of its own volume"
            + (done ? "" : ": refused") }
    }

    func givesBackAll(but defaultUID: String?) {
        for (uid, now) in following where now.isListening { givesBack(uid, now.device, isDefault: uid == defaultUID) }
    }

    /// Core Audio's service restarted and dropped its listeners (S335).
    func restarted() { following.keys.forEach(stopListening) }

    // MARK: The way down

    /// The others play at another gain, so output `uid` goes where that takes it: in its own volume, or as
    /// AudioSync's gain where the volume doesn't take it (S525, S526, S528).
    func lower(_ uid: String) {
        guard let kept = kept[uid], var now = following[uid], now.isListening else { return }
        let gainDb = self.gainDb()
        let silent = !gainDb.isFinite
        let level = silent ? now.asked?.db ?? now.ownDb   // muted where it stands
            : kept.own.position <= 0 ? now.ownDb : asc_master_follower(now.ownDb, kept.gainDb ?? 0, gainDb)
        let asked = Asked(db: level, silent: silent)
        guard now.asked != asked else { return }
        let before = now.asked?.silent == true ? -.infinity : now.gainDb
        guard let read = access.reading(now.device, now.controls) else {
            now.asked = nil
            now.gainDb = silent ? -.infinity : asc_master_follower_gain(level, now.readsDb, false, 0)
            return following[uid] = now
        }
        var to = kept.reads
        if !silent { to.levels = level >= now.ownDb ? kept.own.levels : lowered(kept.own, to: level, now, read) }
        to.muted = kept.own.muted || silent && kept.own.position > 0   // at 0 it is silent, and a raise there unmutes nothing
        let settled = now.sent.isEmpty
        // Written again it would undo a move its user makes meanwhile.
        let isThere = Self.isNear(read.levels, to.levels, 1e-4)
            && now.sent.allSatisfy { Self.isNear($0.levels, to.levels, 1e-4) }
        let movesLevel = !silent && !isThere
        let movesMute = !settled || read.muted != to.muted
        writing = true
        let tookLevel = !movesLevel || write(to.levels, now.device, now.controls)
        // After the level, so an unmute never plays the old one.
        let tookMute = !movesMute || write(mute: to.muted, now.device, now.controls)
        writing = false
        if !tookLevel { to.levels = kept.reads.levels }
        if !tookMute { to.muted = kept.reads.muted }
        now.asked = asked
        now.gainDb = before
        now.muteRefused = silent && !tookMute
        if movesLevel && tookLevel || movesMute && tookMute {
            now.wentDown = true
            sends(&now, uid, to, over: read.levels, muted: read.muted)
        }
        following[uid] = now
        self.kept[uid]?.leaves(to)
        if !tookLevel || now.muteRefused, before > -1 {   // once, not at each step of a drag
            log { "[AudioSync] master: \(uid) refused its way down; AudioSync's gain takes it" }
        }
        shows(uid, refused: !tookLevel)
    }

    /// Each channel under its own level by the same share, their mean at or below `db`.
    private func lowered(_ own: KeptFollower.Level, to db: Double, _ now: Following, _ read: SystemMaster.Reading) -> [Double] {
        // At an end of its range what it reads says nothing about its curve.
        let (at, readsDb) = read.position > 0 && read.position < 1 ? (read.position, read.db) : (own.position, now.ownDb)
        let position = access.position(atMost: db, under: own.position, access.curve(through: at, readsDb, now.device, now.controls))
        return own.levels.map { $0 * position / own.position }
    }

    private func sends(_ now: inout Following, _ uid: String, _ level: KeptFollower.Level, over levels: [Double], muted: Bool = false) {
        writes += 1
        let write = writes
        if now.sent.isEmpty { now.passed = 0 }
        now.sent.append(level)
        (now.from, now.fromMute, now.write) = (levels, muted, write)
        after(SystemMaster.lateFold) { [weak self] in
            guard let self, let now = self.following[uid], now.write == write, !now.sent.isEmpty else { return }
            guard now.isListening else { return self.following[uid] = nil }
            self.shows(uid, late: true)
            self.onGain()
        }
    }

    /// What output `uid` reads after a write, which it may still have to show: until then it is no louder
    /// than before (S525). `refused` or `late`: it won't.
    private func shows(_ uid: String, refused: Bool = false, late: Bool = false) {
        guard var now = following[uid], var kept = kept[uid], var asked = now.asked else { return }
        guard let read = access.reading(now.device, now.controls) else {
            if !asked.silent { now.gainDb = asc_master_follower_gain(asked.db, now.readsDb, false, 0) }
            return following[uid] = now
        }
        let to = kept.reads
        let heardDb = now.readsDb + now.gainDb
        now.readsDb = read.db
        let shown = read.muted == to.muted && (now.sent.isEmpty || Self.isShown(read.levels, to.levels, over: now.from))
        // Between an unmute and a mute, or up and back, it may read like the last of them before the first shows.
        let passes = Self.isNear(read.levels, now.from, Self.rounding)
            && now.sent.dropFirst(now.passed).dropLast().contains { !Self.isNear($0.levels, to.levels, Self.rounding) }
        let isLast = !passes && now.sent.allSatisfy { $0.muted == to.muted }
        let waited = !now.sent.isEmpty
        if shown && isLast || late { now.sent = [] }
        if late, asked.silent, !shown, !read.muted { now.muteRefused = true }
        if shown, isLast, asked.db >= now.ownDb, to.levels == kept.own.levels {   // only computed until it shows
            now.ownDb = access.db(at: kept.own.position, from: read, now.device, now.controls) ?? now.ownDb
            asked.db = now.ownDb
            now.asked = asked
        }
        if !asked.silent {
            // A louder one may pass before the last shows.
            let passing = shown && !passes ? [] : now.sent.dropFirst(now.passed).dropLast()
            let loudestDb = passing.compactMap { access.db(at: $0.position, from: read, now.device, now.controls) }.reduce(read.db, max)
            now.gainDb = asc_master_follower_gain(asked.db, loudestDb, !(shown || late || refused), heardDb)
        }
        following[uid] = now
        guard shown, kept.wrote != nil else { return }
        kept.leaves(KeptFollower.Level(levels: read.levels, muted: to.muted))   // it may have rounded it
        self.kept[uid] = kept
        // Written from an end of its range, where its curve wasn't known, it may read louder than asked (S525).
        guard waited, isLast, !refused, !asked.silent, asc_master_follower_gain(asked.db, read.db, false, 0) < 0,
              zip(lowered(kept.own, to: asked.db, now, read), to.levels).contains(where: { $0 < $1 - 1e-4 }) else { return }
        following[uid]?.asked = nil
        lower(uid)
    }

    // MARK: Its user's own moves

    private func changed(_ uid: String) {
        guard !writing, var now = following[uid], now.isListening,
              let read = access.reading(now.device, now.controls) else { return }
        if !now.sent.isEmpty, !Self.isNear(read.levels, now.from, Self.rounding) {
            let offs = now.sent.dropFirst(now.passed).map { Self.apart($0.levels, read.levels) }
            if let at = offs.indices.min(by: { offs[$0] < offs[$1] }), offs[at] <= SystemMaster.halfStep, at < offs.count - 1 {
                now.passed += at + 1
                now.from = read.levels
                following[uid] = now
            }
        }
        if now.sent.contains(where: { Self.isNear(read.levels, $0.levels, SystemMaster.halfStep) })
            || (!now.sent.isEmpty && Self.isNear(read.levels, now.from, Self.rounding)) {
            shows(uid)
        } else {
            take(uid, read)
        }
        onGain()
    }

    /// What output `uid` reads that AudioSync didn't write is its user's: the level it has from here, with
    /// the others' gain now (S529), or the mute it gets back (S526).
    private func take(_ uid: String, _ read: SystemMaster.Reading) {
        guard var kept = kept[uid], var now = following[uid] else { return }
        now.readsDb = read.db
        let gainDb = self.gainDb()
        // A mute still on its way stays AudioSync's, whatever its user moves first, and so does one an unmute follows.
        var taken = read
        if let last = now.sent.last, now.fromMute == read.muted || now.sent.dropLast().contains(where: { $0.muted == read.muted }) {
            taken.muted = last.muted
        }
        let isDue = taken.muted == now.sent.last?.muted && now.sent.contains { $0.muted != read.muted }
        if kept.takes(taken, gainDb: gainDb.isFinite ? gainDb : lastGainDb()) {
            now.sent = isDue ? now.sent.map { KeptFollower.Level(levels: read.levels, muted: $0.muted) } : []
            now.from = read.levels
            now.ownDb = read.db
            now.gainDb = 0
            now.asked = Asked(db: read.db, silent: !gainDb.isFinite)
        }
        now.muteRefused = false
        following[uid] = now
        self.kept[uid] = kept
        shows(uid)   // a write that shows after its time ends the gain in its place
    }

    // MARK: Core Audio

    private func listen(_ uid: String) {
        guard let now = following[uid] else { return }
        for control in now.controls.all {
            _ = access.listen(now.device, control) { [weak self] in self?.schedule { self?.changed(uid) } }
        }
        following[uid]?.isListening = true
    }

    private func stopListening(_ uid: String) {
        guard let now = following[uid], now.isListening else { return }
        now.controls.all.forEach { access.stopListening(now.device, $0) }
        following[uid]?.isListening = false
    }

    private func write(_ levels: [Double], _ device: AudioDeviceID, _ controls: DeviceVolumeControls) -> Bool {
        zip(controls.volume, levels).map {
            access.write(device, DeviceVolumeControl(part: .volume, element: $0), $1)
        }.contains(noErr)
    }

    private func write(mute: Bool, _ device: AudioDeviceID, _ controls: DeviceVolumeControls) -> Bool {
        controls.mute.map { access.write(device, DeviceVolumeControl(part: .mute, element: $0), mute ? 1 : 0) }
            .contains(noErr)
    }

    /// How far a level reads from the one it was set to, on an output without steps.
    fileprivate static let rounding = 0.005

    fileprivate static func isNear(_ levels: [Double], _ others: [Double], _ slack: Double) -> Bool {
        levels.count == others.count && zip(levels, others).allSatisfy { abs($0 - $1) <= slack }
    }

    static func apart(_ levels: [Double], _ others: [Double]) -> Double {
        levels.count == others.count ? zip(levels, others).map { abs($0 - $1) }.max() ?? 0 : .infinity
    }

    /// `levels` are where `to` was written, or at the nearest step of an output with whole steps.
    private static func isShown(_ levels: [Double], _ to: [Double], over from: [Double]) -> Bool {
        guard isNear(levels, to, SystemMaster.halfStep) else { return false }
        return isNear(levels, to, 1e-4) || from.count != to.count
            || zip(levels, zip(to, from)).allSatisfy { abs($0 - $1.0) <= abs($0 - $1.1) }
    }
}

private extension KeptFollower {
    /// Its user's own move since AudioSync last wrote; true when the level is another.
    @discardableResult
    mutating func takes(_ read: SystemMaster.Reading, gainDb: Double?) -> Bool {
        let was = reads
        let moved = !MasterFollowers.isNear(read.levels, was.levels, MasterFollowers.rounding)
        if read.muted != was.muted { own.muted = read.muted }
        if moved { (own.levels, self.gainDb, found) = (read.levels, gainDb, nil) }
        if moved || read.muted != was.muted { leaves(Level(levels: read.levels, muted: read.muted)) }
        return moved
    }
}
