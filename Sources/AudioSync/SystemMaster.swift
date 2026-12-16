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
    private(set) var keys: Set<String>
    /// The first launch after an update can't tell a new speaker from one
    /// that played at the default 60, so every speaker it lists counts as met.
    private let countsListed: Bool

    /// `known`: the speakers earlier settings name.
    init(stored: Set<String>?, fresh: Bool, known: Set<String>) {
        keys = stored ?? (fresh ? [] : known)
        countsListed = stored == nil && !fresh
    }

    mutating func listed(_ keys: [String]) {
        if countsListed { self.keys.formUnion(keys) }
    }

    /// Whether `key` is new, as it is about to play; `hasRow`: its level is stored.
    mutating func switchedOn(_ key: String, hasRow: Bool) -> Bool {
        keys.insert(key).inserted && !hasRow
    }

    mutating func moved(_ old: String, to new: String) {
        if keys.contains(old) { keys.insert(new) }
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
    func writeDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement, _ db: Double) -> OSStatus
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

        fileprivate var level: AscMasterLevel { AscMasterLevel(position: position, db: db) }
    }

    /// A lower volume written for an arrival. Core Audio may apply it after
    /// the call returns, so a reading counts only once it got there.
    private struct Fold {
        let output: Output
        let arrival: AscMasterArrival
        let asked: AscMasterWrite
        let found: Reading
        let last: MasterMemory.Last?
        /// The master position every speaker plays with until then.
        let before: Double

        func isShown(_ now: Reading) -> Bool {
            if asked.to_zero { return now.position <= 1e-4 }
            // An output with whole steps may round up a little.
            return now.db <= asked.level_db + min(0.25, (found.db - asked.level_db) / 3)
        }

        /// The output rounds down by a step at most; anything lower is the user's.
        func isEcho(_ now: Reading) -> Bool { isShown(now) && (asked.to_zero || now.db > asked.level_db - 3) }

        /// What the output shows once the write is through.
        var target: Reading {
            Reading(position: asked.to_zero ? 0 : found.position, db: asked.to_zero ? -.infinity : asked.level_db,
                    muted: found.muted)
        }
    }

    /// What the app keeps and this asks for.
    struct Host {
        /// An output's own row, 0 to 100; nil when it was never heard through one.
        var row: (String) -> Double? = { _ in nil }
        var setRow: (String, Double) -> Void = { _, _ in }
        /// AudioSync's own master, 0 to 100.
        var inAppMaster: () -> Double = { 100 }
        var setInAppMaster: (Double) -> Void = { _ in }
        var save: (MasterMemory) -> Void = { _ in }
        /// A gain, the master or the model may have changed.
        var changed: () -> Void = {}
        var notice: (MasterNotice) -> Void = { _ in }
    }

    private(set) var memory: MasterMemory
    private(set) var output: Output?
    /// nil while the default output has no volume to be the master.
    private(set) var reading: Reading? {
        didSet {
            // A drag down to 0 passes every level, so only 5 or above counts (S429).
            if let reading, reading.position >= 0.05 { heard(reading.position * 100) }
        }
    }
    /// A session plays.
    private(set) var streaming = false

    private let access: SystemVolumeAccess
    private let host: Host
    private let schedule: (@escaping () -> Void) -> Void
    private let after: (Double, @escaping () -> Void) -> Void
    private let log: (() -> String) -> Void
    /// `memory.last` before a volume change that the data source's own change may still follow.
    private var beforeSwap: MasterMemory.Last?
    /// How long Core Audio may take, in seconds, to report one change after another.
    private static let settleTime = 0.5
    private var controls = DeviceVolumeControls()
    /// Each channel's last volume while one was above 0, on an output with one per channel.
    private var balance: [AudioObjectPropertyElement: Double] = [:]
    /// The fold whose lower volume the output hasn't shown yet.
    private var fold: Fold?
    /// One that settled with nothing shown: the lower volume may still come.
    private var lateFold: Fold?
    /// The user's last move during a fold.
    private var queued: (() -> Void)?
    /// The position the user set, 0 to 1, until the output shows it.
    private var asked: Double?
    private var writes = 0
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
        // Passed on as it is, so a master of 100 stays exactly 1.
        guard isSystemVolume else { return held && !isDefault ? 0 : host.inAppMaster() }
        if let fold { return !isDefault && (held || silence != nil) ? 0 : fold.before }
        let gains = asc_master_gains(master())
        return VolumeCurve.position(gain: isDefault ? gains.default_output : gains.others)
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
        let gain = fold.map { asc_master_position_db($0.before) }
            ?? asc_master_saved(master(), Self.saved(memory.last)).gain_db
        return asc_master_first_row(uid == nil, gain)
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
        if !sameOutput {
            queued = nil
            closeFold()
            lateFold = nil
            asked = nil
        }
        let found = next.map { DeviceVolumeControls.find(on: $0.device, access) } ?? DeviceVolumeControls()
        if next != output || found != controls {
            stopListening()
            controls = found
            balance = [:]
            if let next {
                for control in found.all {
                    _ = access.listen(next.device, control) { [weak self] in
                        self?.schedule { self?.volumeChanged() }
                    }
                }
            }
        }
        if !sameOutput, next?.uid == output?.uid, let beforeSwap { memory.last = beforeSwap }
        if !sameOutput { beforeSwap = nil }
        let wasReadable = reading != nil
        output = next
        let now = read()
        if let now, sameOutput, wasReadable { return take(now) }
        if now == nil { closeFold() }
        reading = now
        guard !sameOutput || wasReadable != (now != nil) else { return }
        // Off, only the master's own value moves over; K waits for the next start.
        if streaming || (now == nil && next != nil && memory.last?.systemVolume == true) { arrive() }
        host.changed()
    }

    /// Core Audio's service restarted and dropped its listeners (S335).
    func restarted() {
        stopListening()
        controls = DeviceVolumeControls()
    }

    /// A session's speakers are about to play through the default output `now`.
    func start(_ now: Output?) {
        follow(now)
        streaming = true
        arrive()
        host.changed()
    }

    /// Nothing is written: the default output keeps the level it has (S494).
    func stop() {
        closeFold()
        streaming = false
    }

    /// Output `old` is listed under the new UID `new` (S384).
    func moved(_ old: String, to new: String) {
        guard memory.folded.remove(old) != nil || memory.last?.output == old else { return }
        memory.folded.insert(new)
        if memory.last?.output == old { memory.last?.output = new }
        if let level = memory.heard.removeValue(forKey: old) { memory.heard[new] = level }
        host.save(memory)
    }

    private func stopListening() {
        guard let output else { return }
        for control in controls.all { access.stopListening(output.device, control) }
    }

    private func volumeChanged() {
        guard reading != nil, var swapped = output else { return }
        if let source = access.dataSource(swapped.device), source != swapped.source {
            swapped.source = source
            return follow(swapped)
        }
        // A device that doesn't answer for a moment keeps its level; one that is gone stops being the default.
        guard let now = read() else { return }
        take(now)
    }

    private func take(_ now: Reading) {
        guard let before = reading, now != before else { return }
        if let fold {
            if fold.isShown(now) { settle(fold, now) } else { reading = now }
            return host.changed()
        }
        if let late = lateFold, now.db != before.db {
            lateFold = nil
            if late.isEcho(now) {
                settle(late, now)
                return host.changed()
            }
        }
        reading = now
        let moved = asked == nil && abs(now.position - before.position) > 1e-4   // else AudioSync's own write shows
        if moved || (before.muted && !now.muted) { held = false }
        noteShown()
        if streaming {
            if output?.source != nil, beforeSwap == nil {
                beforeSwap = memory.last
                after(Self.settleTime) { [weak self] in self?.beforeSwap = nil }
            }
            remember()
        }
        host.changed()
    }

    private func read() -> Reading? {
        guard let device = output?.device, !controls.volume.isEmpty else { return nil }
        let volume = controls.read(device, access)
        if controls.volume.count > 1, volume.volume ?? 0 > 0 {
            for element in controls.volume {
                balance[element] = access.read(device, DeviceVolumeControl(part: .volume, element: element))
            }
        }
        guard let position = volume.volume, let db = meanDb({ access.readDb(device, $0) }),
              position <= 0 || db.isFinite else { return nil }
        return Reading(position: position, db: db, muted: volume.muted == true)
    }

    /// The mean over the volume's controls, without a channel that is fully
    /// down; minus infinity when all are, nil when one gives no dB.
    private func meanDb(_ of: (AudioObjectPropertyElement) -> Double?) -> Double? {
        let values = controls.volume.compactMap(of).filter { !$0.isNaN }
        guard !values.isEmpty, values.count == controls.volume.count else { return nil }
        let heard = values.filter(\.isFinite)
        return heard.isEmpty ? -.infinity : heard.reduce(0, +) / Double(heard.count)
    }

    // MARK: The user's moves

    /// The user set the master to `level`, 0 to 100; false where the master
    /// is AudioSync's own and the app sets it.
    func set(_ level: Double, by source: MasterSource) -> Bool {
        guard let device = output?.device, let now = reading else { return false }
        let level = MasterMute.snapped(level)
        guard fold == nil else {
            queued = { [weak self] in _ = self?.set(level, by: source) }
            if level > 0 || source != .mute { asked = level / 100 }
            return true
        }
        var wrote = false
        if source == .mute, level == 0, !controls.mute.isEmpty {
            wrote = write(mute: true, device)
        } else {
            if source == .mute, level == 0, now.position > 0 { heard(now.position * 100) }
            if now.muted, level > 0 { wrote = write(mute: false, device) }
            let levels = channelLevels(level / 100)
            asked = levels.map(\.level).reduce(0, +) / Double(max(1, levels.count))
            let results = levels.map {
                access.write(device, DeviceVolumeControl(part: .volume, element: $0.element), $0.level)
            }
            if results.contains(noErr) { wrote = true } else { asked = nil }
        }
        // A press of mute is no move that ends the held silence.
        if wrote, level > 0 || source != .mute { held = false }
        wroteByUser(now)
        return true
    }

    /// What to write to each volume control for a mean of `position`: the
    /// channels move together and stop when the louder one is at its top.
    private func channelLevels(_ position: Double) -> [(element: AudioObjectPropertyElement, level: Double)] {
        let shares = controls.volume.map { balance[$0] ?? 1 }
        let mean = shares.reduce(0, +) / Double(max(1, shares.count))
        guard mean > 0, let top = shares.max() else { return controls.volume.map { ($0, position) } }
        let factor = min(position / mean, 1 / top)
        return zip(controls.volume, shares).map { ($0, $1 * factor) }
    }

    /// The user's unmute: the mute alone goes, so the level stays. At 0
    /// without a mute it goes to a level the master really had here.
    func unmute() {
        guard let output, let now = reading else { return }
        guard fold == nil else {
            asked = nil
            queued = { [weak self] in self?.unmute() }
            return
        }
        let device = output.device
        guard now.muted else {
            if MasterMute.isMuted(shown) {
                _ = set(memory.heard[output.key] ?? memory.lastHeard ?? VolumeKeys.step, by: .mute)
            }
            return
        }
        if write(mute: false, device) { held = false }
        wroteByUser(now)
    }

    private func heard(_ level: Double) {
        guard let output else { return }
        memory.heard[output.key] = level
        memory.lastHeard = level
    }

    private func wroteByUser(_ before: Reading) {
        reading = read() ?? before
        noteShown()
        if asked != nil {
            afterWrite { [weak self] in
                self?.asked = nil
                self?.host.changed()
            }
        }
        if streaming { remember() }
        host.changed()
    }

    private func noteShown() {
        if let asked, let reading, abs(asked - reading.position) < 0.005 { self.asked = nil }
    }

    /// Runs `late` when the output has had its time, unless another write came since.
    private func afterWrite(_ late: @escaping () -> Void) {
        writes += 1
        let write = writes
        after(Self.settleTime) { [weak self] in
            if self?.writes == write { late() }
        }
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

    /// The fold, K and what the others keep, for the default output now.
    private func arrive() {
        guard fold == nil else { return }
        lateFold = nil
        guard let output, let found = reading else { return arriveInApp() }
        let last = memory.last
        let row = host.row(output.uid)
        let arrival = AscMasterArrival(
            arrival: arrivalKind(output), old_master: host.inAppMaster(), saved: Self.saved(last),
            found: found.level, muted: found.muted, lowest_db: lowestDb(output.device) ?? found.db,
            folded: memory.folded.contains(output.uid), has_row: row != nil, row: row ?? 0)
        let asked = asc_master_lower(arrival)
        let update = arrival.arrival == UInt32(ASC_MASTER_ARRIVAL_UPDATE)
        let arriving = Fold(output: output, arrival: arrival, asked: asked, found: found, last: last,
                            before: update ? host.inAppMaster() : asc_master_for_gain(last?.gainDb ?? -.infinity))
        guard asked.writes else { return settle(arriving, nil) }
        if asked.to_zero {   // the old master was at 0, so nobody heard the level found
            memory.heard[output.key] = nil
            memory.lastHeard = nil
        }
        held = last?.silent ?? false
        fold = arriving
        let wrote = lower(asked, from: found, output.device)
        guard fold != nil else { return }   // a listener showed it already
        let now = read()
        if !wrote || now.map(arriving.isShown) == true { return settle(arriving, now) }
        afterWrite { [weak self] in
            guard let self, let fold = self.fold else { return }
            let now = self.read() ?? self.reading
            self.settle(fold, now)
            if now?.db == fold.found.db { self.lateFold = fold }
            self.host.changed()
        }
    }

    /// The session ends or the default output changes before the output
    /// showed the fold: its write is on the way, so it counts as through.
    private func closeFold() {
        guard let fold else { return }
        let now = read()
        let shown = now.map(fold.isShown) == true
        settle(fold, shown ? now : fold.target)
        if !shown { lateFold = fold }
    }

    /// The offset, the row and the notice of `fold`, from what the output
    /// shows after its write, nil without one.
    private func settle(_ fold: Fold, _ readBack: Reading?) {
        self.fold = nil
        defer {
            let move = queued
            queued = nil
            move?()
        }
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
        if settled.has_row { host.setRow(output.uid, settled.row) }
        log {
            let db = { (value: Double) in String(format: "%.2f dB", value) }
            var parts = ["found \(db(found.db)) at \(String(format: "%.3f", found.position))"]
            if found.muted { parts.append("muted") }
            if asked.writes {
                parts.append("asked for " + (asked.to_zero ? "position 0" : db(asked.level_db)))
                parts.append(readBack == nil ? "not read back" : "now \(db(level.db))")
            }
            parts.append("K " + db(settled.offset.k_db))
            if settled.has_row { parts.append("row \(Int(settled.row))") }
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
            return .lower(now: now.position * 100, before: before)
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
    /// the gain the others had (S505, S506).
    private func arriveInApp() {
        if let last = memory.last, last.systemVolume {
            host.setInAppMaster(asc_master_for_gain(last.gainDb ?? -.infinity))
        }
        held = memory.last?.silent ?? false
        memory.fresh = false
        remember()
        log { "[AudioSync] master: AudioSync's own at \(Int(self.host.inAppMaster().rounded())), since "
            + "\(self.output?.uid ?? "no default output") has no volume to follow" }
    }

    /// False when the output refused it on every control.
    private func lower(_ asked: AscMasterWrite, from found: Reading, _ device: AudioDeviceID) -> Bool {
        var wrote = false
        for element in controls.volume {
            if asked.to_zero {
                wrote = access.write(device, DeviceVolumeControl(part: .volume, element: element), 0) == noErr || wrote
            } else if let db = access.readDb(device, element), db.isFinite {
                // The same step on each channel keeps their balance.
                wrote = access.writeDb(device, element, db + asked.level_db - found.db) == noErr || wrote
            }
        }
        return wrote
    }

    /// The dB of the lowest whole percent that isn't position 0's; nil when
    /// the device doesn't say, and then nothing may be lowered.
    private func lowestDb(_ device: AudioDeviceID) -> Double? {
        guard let silent = meanDb({ access.db(at: 0, device, $0) }) else { return nil }
        for percent in 1...100 {
            if let db = meanDb({ access.db(at: Double(percent) / 100, device, $0) }), db > silent + 0.001 { return db }
        }
        return nil
    }

    // MARK: What is kept

    private func remember() {
        guard fold == nil else { return }
        keep(asc_master_saved(master(), Self.saved(memory.last)), output)
    }

    private func keep(_ saved: AscSavedMaster, _ output: Output?) {
        let finite = { (value: Double) in value.isFinite ? value : 0 }   // JSON holds no infinity
        memory.last = MasterMemory.Last(
            kDb: finite(saved.offset.k_db), anchorDb: finite(saved.offset.anchor_db),
            gainDb: saved.gain_db.isFinite ? saved.gain_db : nil, position: finite(saved.position),
            silent: saved.silent, output: output?.uid, source: output?.source, systemVolume: isSystemVolume)
        host.save(memory)
    }

    private static func saved(_ last: MasterMemory.Last?) -> AscSavedMaster {
        AscSavedMaster(offset: AscMasterOffset(k_db: last?.kDb ?? 0, anchor_db: last?.anchorDb ?? 0),
                       gain_db: last?.gainDb ?? -.infinity, position: last?.position ?? 0,
                       silent: last?.silent ?? false)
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

    func writeDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement, _ db: Double) -> OSStatus {
        var address = Self.address(kAudioDevicePropertyVolumeDecibels, element)
        var value = Float32(db)
        return AudioObjectSetPropertyData(device, &address, 0, nil, UInt32(MemoryLayout<Float32>.size), &value)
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
