// Plays the Mac's random volume orders 1 to 66000 and a few fixed steps against SystemMaster.swift and prints every
// order that breaks the law, with how loud and for how long. No window, no sound, and no device is read or written.
// Run it with: Tests/mac-orders.sh
import Foundation
import AppKit
import AudioToolbox
import AVFoundation
import CAudioSyncCore
import CoreAudio
import CoreServices
import ImageIO
import Network
import dnssd

var failedChecks = 0
func check(_ ok: Bool, _ name: String, _ detail: @autoclosure () -> String = "") {
    let d = detail()
    print((ok ? "✅ PASS  " : "❌ FAIL  ") + name + (d.isEmpty ? "" : "  — " + d))
    if !ok { failedChecks += 1 }
}
setlinebuf(stdout)

// MARK: The master is the default output's own volume (SystemMaster.swift)
do {
    /// The Mac's outputs: a volume whose dB runs in a straight line from `low` at position 0 to 0 at 1, and a mute.
    final class FakeMac: SystemVolumeAccess {
        struct Output {
            var position: Double
            var muted = false
            var low = -64.5
            /// Position 0 reads as minus infinity rather than `low`.
            var infiniteAtZero = false
            var hasVolume = true
            /// What the headphone jack changes on an output that keeps its UID.
            var source: UInt32?
            /// The volume of channels 1 and 2, on an output that has none for both.
            var channels: [AudioObjectPropertyElement: Double] = [:]
            /// The mute is there and doesn't answer.
            var hidesMute = false
            /// Every write answers with an error and changes nothing.
            var refuses = false
            /// A written volume goes to the nearest of this many steps.
            var steps: Double?
        }
        var outputs: [AudioDeviceID: Output] = [:]
        var volumeWrites = 0, muteWrites = 0
        /// Writes answer at once and count only at `deliver`, as Core Audio may do.
        var late = false
        private var undelivered: [(device: AudioDeviceID, show: () -> Void)] = []
        var waiting: Int { undelivered.count }
        /// The outputs those writes are for, the oldest first.
        var waitingOn: [AudioDeviceID] { undelivered.map(\.device) }
        func deliver(_ count: Int = .max) {
            let due = undelivered.prefix(count)
            undelivered.removeFirst(due.count)
            due.forEach { $0.show() }
        }
        /// The writes on their way change nothing after all.
        func lose() { undelivered = [] }
        /// Every volume write, with the one the output had then.
        var written: [(from: Double, to: Double, channel: Int)] = []
        /// The volumes an output keeps for the data sources not in use.
        var parked: [UInt32: (position: Double, channels: [AudioObjectPropertyElement: Double])] = [:]
        private var listeners: [AudioDeviceID: [DeviceVolumeControl: () -> Void]] = [:]
        var listened: Set<AudioDeviceID> { Set(listeners.filter { !$0.value.isEmpty }.keys) }

        func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool {
            guard let output = outputs[device], output.hasVolume else { return false }
            return control.part == .volume && !output.channels.isEmpty
                ? output.channels[control.element] != nil : control.element == kAudioObjectPropertyElementMain
        }
        func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? {
            guard isSettable(device, control), let output = outputs[device],
                  control.part == .volume || !output.hidesMute else { return nil }
            return control.part == .volume ? output.channels[control.element] ?? output.position : output.muted ? 1 : 0
        }
        func preferredStereoChannels(_ device: AudioDeviceID) -> [AudioObjectPropertyElement]? { nil }
        func dataSource(_ device: AudioDeviceID) -> UInt32? { outputs[device]?.source }
        func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
            if control.part == .volume { volumeWrites += 1 } else { muteWrites += 1 }
            guard outputs[device]?.refuses == false else { return OSStatus(kAudioHardwareIllegalOperationError) }
            let source = outputs[device]?.source
            if control.part == .volume { written.append((read(device, control) ?? 0, value, max(0, Int(control.element) - 1))) }
            let edit = { (output: inout Output) in
                let level = output.steps.map { (value * $0).rounded() / $0 } ?? value
                if control.part == .mute {
                    output.muted = value > 0.5
                } else if output.channels[control.element] != nil {
                    output.channels[control.element] = level
                } else {
                    output.position = level
                }
            }
            if late {
                undelivered.append((device, { [unowned self] in
                    if control.part == .volume, let source, self.outputs[device]?.source != source {
                        guard self.parked[source]?.channels[control.element] == nil else {
                            self.parked[source]?.channels[control.element] = value
                            return
                        }
                        self.parked[source]?.position = value
                    } else {
                        self.change(device, edit)
                    }
                }))
            } else {
                change(device, edit)
            }
            return OSStatus(kAudioHardwareNoError)
        }
        func listen(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ changed: @escaping () -> Void) -> Bool {
            listeners[device, default: [:]][control] = changed
            return true
        }
        func stopListening(_ device: AudioDeviceID, _ control: DeviceVolumeControl) { listeners[device]?[control] = nil }

        func readDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
            outputs[device].flatMap { db(at: $0.channels[element] ?? $0.position, device, element) }
        }
        func db(at scalar: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
            outputs[device].flatMap {
                $0.hasVolume ? ($0.infiniteAtZero && scalar <= 0 ? -.infinity : $0.low * (1 - scalar)) : nil
            }
        }

        /// A change from anywhere, which Core Audio reports.
        func change(_ device: AudioDeviceID, _ edit: (inout Output) -> Void) {
            if var output = outputs[device] {
                edit(&output)
                outputs[device] = output
            }
            listeners[device]?.values.forEach { $0() }
        }
    }

    /// The app around the master, on that Mac.
    final class FakeApp {
        let mac: FakeMac
        var rows: [String: Double]
        var inApp: Double
        var kept: MasterMemory
        var presets: [SpeakerPreset] = []
        private var presetFolds = PresetFolds()
        var notices: [MasterNotice] = []
        /// AudioSync's own master as the settings have it.
        var forOlder: Double?
        /// How often the app was told to give every speaker its gain again.
        var gainPushes = 0
        var unmuteTo: Double?
        /// What waits for time to pass.
        private var timers: [(due: Double, run: () -> Void)] = []
        private var clock = 0.0
        func timeOut(_ seconds: Double = 10) {
            let end = clock + seconds
            while let next = timers.indices.min(by: { timers[$0].due < timers[$1].due }), timers[next].due <= end {
                let timer = timers.remove(at: next)
                clock = timer.due
                timer.run()
            }
            clock = end
        }
        private(set) lazy var master: SystemMaster = {
            var host = SystemMaster.Host()
            host.row = { [unowned self] in self.rows[$0] }
            host.setRow = { [unowned self] in self.rows[$0] = $1 }
            host.foldPresets = { [unowned self] uid, fold, moved in
                self.presets = self.presetFolds.folded(self.presets, "lc:" + uid, own: self.rows[uid], fold, moved)
            }
            host.foldPresetsWhole = { [unowned self] in
                self.presets = self.presets.map { $0.foldingMaster(at: 100, zones: []) }
            }
            host.inAppMaster = { [unowned self] in self.inApp }
            host.setInAppMaster = { [unowned self] in self.inApp = $0 }
            host.setInAppUnmute = { [unowned self] in self.unmuteTo = $0 }
            host.save = { [unowned self] in
                self.kept = $0
                self.forOlder = self.master.forOlderVersions
            }
            host.changed = { [unowned self] in
                self.forOlder = self.master.forOlderVersions
                self.gainPushes += 1
            }
            host.notice = { [unowned self] in self.notices.append($0) }
            return SystemMaster(memory: kept, access: mac, host: host, schedule: { $0() },
                                after: { [unowned self] in self.timers.append((self.clock + $0, $1)) }, log: { _ in })
        }()
        /// The master position every speaker but the default output plays with.
        var others: Double { master.position(for: nil) }
        /// A move of a slider held since `epoch`, as the window, the panel and the phone page send it.
        func slide(to level: Double, since epoch: Int) {
            if epoch == master.epoch { _ = master.set(level, by: .slider) }
        }
        /// Local speaker `uid`'s row and master together, 0 to 100.
        func loudness(of uid: String) -> Double { (rows[uid] ?? 100) * master.position(for: uid) / 100 }

        init(_ mac: FakeMac, rows: [String: Double] = [:], inApp: Double = 100, kept: MasterMemory = MasterMemory()) {
            self.mac = mac
            self.rows = rows
            self.inApp = inApp
            self.kept = kept
        }

        /// AudioSync again, with what its settings hold.
        func relaunched() -> FakeApp {
            let stored = (try? JSONEncoder().encode(kept)).flatMap { try? JSONDecoder().decode(MasterMemory.self, from: $0) }
            let app = FakeApp(mac, rows: rows, inApp: inApp, kept: stored ?? MasterMemory())
            app.presets = presets
            return app
        }
    }

    let speakers = SystemMaster.Output(uid: "built-in", device: 41)
    let headphones = SystemMaster.Output(uid: "headphones", device: 52)
    let hdmi = SystemMaster.Output(uid: "hdmi", device: 63)
    func macWith(_ position: Double, muted: Bool = false) -> FakeMac {
        let mac = FakeMac()
        mac.outputs = [41: .init(position: position, muted: muted), 52: .init(position: 0.4),
                       63: .init(position: 0, hasVolume: false)]
        return mac
    }
    func db(_ position: Double) -> Double { 60 * log10(position / 100) }
    func position(_ db: Double) -> Double { 100 * pow(10, min(0, db) / 60) }
    func near(_ a: Double, _ b: Double) -> Bool { abs(a - b) < 0.01 }

    // covers: S493, S506 (Master turned down right before a stop, and another output before the next start)
    do {
        let inside = SystemMaster.Output(uid: "built-in", device: 41, source: 1)
        let jack = SystemMaster.Output(uid: "built-in", device: 41, source: 2)
        /// The others at the next start on `next` and ten minutes later, after Master went from 70 to `to`.
        func othersLater(_ to: Double, inTheApp: Bool, shownBefore: Bool, on next: SystemMaster.Output) -> [Double] {
            let mac = macWith(0.7)
            let first = next.source == nil ? speakers : inside
            mac.outputs[41]?.source = first.source
            let app = FakeApp(mac, kept: MasterMemory(fresh: true))
            app.master.start(first)
            if inTheApp {
                mac.late = !shownBefore
                _ = app.master.set(to * 100, by: .slider)
            } else if shownBefore {
                mac.change(41) { $0.position = to }
            } else {
                mac.outputs[41]?.position = to   // Core Audio tells of it later
            }
            app.master.stop()
            mac.deliver()
            mac.late = false
            if !inTheApp, !shownBefore { mac.change(41) { $0.position = to } }
            app.timeOut()
            if next.source != nil {
                mac.outputs[41]?.source = next.source
                mac.outputs[41]?.position = 0.5
            }
            app.master.follow(next)
            app.master.start(next)
            let atOnce = app.others
            app.timeOut(600)
            return [atOnce, app.others]
        }
        let nexts: [(name: String, output: SystemMaster.Output)] = [
            ("the headphones", headphones), ("an output without a volume", hdmi), ("the jack", jack), ("the same output", speakers),
        ]
        for (name, output) in nexts {
            for to in [0.11, 0.0] {
                let law = to > 0 ? position(-64.5 * (1 - to)) : 0
                for inTheApp in [true, false] {
                    let way = "\(name), to \(Int(to * 100)) \(inTheApp ? "in the app" : "in macOS")"
                    let shown = othersLater(to, inTheApp: inTheApp, shownBefore: true, on: output)
                    check(shown.allSatisfy { near($0, law) },
                          "system master: a turn down shown before a stop holds on \(way)", "\(shown), not \(law)")
                    let unshown = othersLater(to, inTheApp: inTheApp, shownBefore: false, on: output)
                    check(unshown.allSatisfy { near($0, law) },
                          "system master: a turn down not shown before a stop holds on \(way)",
                          "\(unshown), not \(law): \(db(unshown[0]) - db(law)) dB over, and \(db(unshown[1]) - db(law)) ten minutes later")
                }
            }
        }
    }

    // covers: S500, S502 (two moves right before the first start that show one by one after it)
    do {
        let ways: [(name: String, found: Double, steps: Double?, old: Double, moves: [Double])] = [
            ("after an old master of 0", 0.7, nil, 0, [0, 60]), ("on 16 steps", 0.6875, 16, 50, [16, 90]),
        ]
        for way in ways {
            for late in [false, true] {
                let mac = macWith(way.found)
                mac.outputs[41]?.steps = way.steps
                mac.late = late
                let app = FakeApp(mac, rows: ["built-in": 60], inApp: way.old)
                app.master.follow(speakers)
                for level in way.moves { _ = app.master.set(level, by: .slider) }
                app.master.start(speakers)
                var played: [Double] = [app.others]
                while mac.waiting > 0 {
                    mac.deliver(1)
                    played.append(app.others)
                }
                app.timeOut()
                played.append(app.others)
                check(played.allSatisfy { $0 < way.old + 0.01 },
                      "system master: two moves \(late ? "not shown" : "shown") before the first start raise nobody \(way.name)",
                      "\(played.map { db($0) }) dB, not over \(db(way.old))")
            }
        }
    }

    // covers: S493, S494, S500, S502, S506 (any order of events, on outputs that show a write late, rounded or channel by channel)
    do {
        struct SeededRandom {   // SplitMix64
            var state: UInt64
            mutating func next() -> Double {
                state &+= 0x9E37_79B9_7F4A_7C15
                var z = state
                z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
                z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
                return Double((z ^ (z >> 31)) >> 11) / Double(1 << 53)
            }
            mutating func below(_ count: Int) -> Int { Int(next() * Double(count)) }
            mutating func chance(_ share: Double) -> Bool { next() < share }
        }
        /// One random sequence, with what S500, S502 and S506 say beside it, worked out from the volume the Mac really has.
        final class Sequence {
            struct Kept { var gain: Double?, silent: Bool, position: Double, key: String? }
            struct Pending { var gain: Double, update: Bool, held: Bool, found: [Double], wanted: [Double], toZero: Bool, age = 0.0, isGone = false }
            enum Writes { case none, fold, user }
            typealias Wrote = ArraySlice<(from: Double, to: Double, channel: Int)>

            let mac = FakeMac()
            var app: FakeApp
            var random: SeededRandom
            var steps: [String] = []
            var problem: String?
            let losesWrites: Bool
            let hasJack: Bool
            var ages: [Double] = []
            /// Which of the writes on their way are from before their output's fold.
            var areOlder: [Bool] = []
            /// The channels at one of those, and the volumes that count meanwhile.
            var stale: Set<Int> = []
            var counting: [Double] = []
            /// AudioSync's writes to each output within the last 3 s, and those there were at its fold, with the level it took.
            var recent: [String: [(level: Double, channel: Int, age: Double)]] = [:]
            var early: [String: (writes: [(level: Double, channel: Int, age: Double)], fold: [Double], age: Double)] = [:]
            /// A slider held since the last step: the epoch then, and K.
            var slider: (epoch: Int, kDb: Double)?
            var balances: [String: [Double]] = [:]

            var output = SystemMaster.Output(uid: "built-in", device: 41)
            var streaming = false
            var fresh: Bool
            /// AudioSync's own master in dB.
            var own: Double
            var kept: Kept?
            var offset = AscMasterOffset()
            var held = false
            var pending: Pending?
            /// The user's last level from the app, for half a second, and whether the Mac has shown it.
            var asking: (position: Double, age: Double, shown: Bool)?
            /// Those left by a change of the default output before they showed.
            var left: [String: Pending] = [:]
            var folded: Set<String> = []
            /// The most the default output may play at until the next move, in dB.
            var ceiling: Double?
            var (sinceUnmute, sinceJack, sinceMove) = (10.0, 10.0, 10.0)
            var unplugged: [String: FakeMac.Output] = [:]
            /// A start found the output turned down during the silence.
            var startsLower = false

            init(seed: UInt64) {
                random = SeededRandom(state: seed)
                mac.late = random.chance(0.7)
                losesWrites = random.chance(0.15)
                hasJack = random.chance(0.5)
                fresh = random.chance(0.15)
                for device in [AudioDeviceID(41), 52] {
                    var made = FakeMac.Output(position: random.chance(0.1) ? 0 : 0.15 + 0.85 * random.next())
                    made.muted = random.chance(0.1)
                    made.infiniteAtZero = random.chance(0.3)
                    made.steps = [nil, 64, 16][random.below(3)]
                    if random.chance(0.5) { made.channels = [1: 0.3 + 0.7 * random.next(), 2: 0.3 + 0.7 * random.next()] }
                    if let steps = made.steps {
                        made.position = (made.position * steps).rounded() / steps
                        made.channels = made.channels.mapValues { ($0 * steps).rounded() / steps }
                    }
                    if device == 41, hasJack { made.source = 1 }
                    mac.outputs[device] = made
                }
                mac.outputs[63] = .init(position: 0, hasVolume: false)
                if hasJack, let inside = mac.outputs[41] {
                    let round = { (value: Double) in inside.steps.map { (value * $0).rounded() / $0 } ?? value }
                    let levels = [round(0.3 + 0.7 * random.next()), round(0.3 + 0.7 * random.next())]
                    mac.parked[2] = (round(0.4), inside.channels.isEmpty ? [:] : [1: levels[0], 2: levels[1]])
                }
                var rows: [String: Double] = [:]
                for uid in ["built-in", "headphones"] where random.chance(0.8) { rows[uid] = (20 + 80 * random.next()).rounded() }
                let inApp = random.chance(0.05) ? 0 : 5 + 95 * random.next()
                own = 60 * log10(inApp / 100)
                app = FakeApp(mac, rows: rows, inApp: inApp, kept: MasterMemory(fresh: fresh))
                output.source = mac.outputs[41]?.source
                learn()
                app.master.follow(output)
            }

            // What the Mac really has.
            var key: String { "\(output.uid)/\(output.source ?? 0)" }
            var real: [Double] { mac.outputs[output.device].map(channels) ?? [] }
            /// What counts of it: nothing that was written before the fold.
            var levels: [Double] { stale.isEmpty ? real : counting }
            func channels(_ real: FakeMac.Output) -> [Double] {
                guard real.hasVolume else { return [] }
                guard !real.channels.isEmpty else { return [real.position] }
                let (left, right): (Double, Double) = (real.channels[1] ?? 0, real.channels[2] ?? 0)
                return [left, right]
            }
            var readable: Bool { !levels.isEmpty }
            var muted: Bool { mac.outputs[output.device]?.muted == true }
            func mean(_ levels: [Double]) -> Double {
                let sum: Double = levels.reduce(0, +)
                return sum / Double(max(1, levels.count))
            }
            var level: Double { mean(levels) }
            var levelDb: Double { mac.db(at: level, output.device, 1) ?? -.infinity }
            func learn() { if levels.count > 1, balances[key] == nil { balances[key] = levels } }

            // The law.
            var gain: Double { readable ? gain(at: levelDb) : own }
            func gain(at db: Double) -> Double {
                let raised = offset.k_db < 0 && offset.anchor_db < -1e-3 && db > offset.anchor_db
                return raised ? (offset.anchor_db + offset.k_db) * db / offset.anchor_db : db + offset.k_db
            }
            var allowed: Double {
                if held || (readable && (muted || level <= 0)) { return -.infinity }
                return min(0, pending?.gain ?? gain)
            }
            func keep() {
                let silent = held || (readable ? level <= 0 : own == -.infinity)
                kept = Kept(gain: silent ? kept?.gain : pending?.gain ?? gain, silent: silent,
                            position: level, key: readable ? key : nil)
            }
            func anchor(_ gain: Double?, at position: Double? = nil) {
                offset = AscMasterOffset()
                let position = position ?? level
                if let gain, gain.isFinite, position > 0, let db = mac.db(at: position, output.device, 1) {
                    offset = AscMasterOffset(k_db: gain - db, anchor_db: db)
                }
            }
            /// A level that came during the wait on an output with a headphone jack, and how long ago.
            var maybeJack: (fold: [Double], levels: [Double], from: [Double], age: Double)?
            /// From an old master of 0, also once its output is back: a 0 the user asked for himself counts from the level found (S502).
            func isToZero(_ fold: Pending) -> Bool { fold.toZero }
            /// `orFound`: some channels may still be where they were.
            func isShown(_ fold: Pending, orFound: Bool = false) -> Bool {
                let slack: Double = isToZero(fold) ? 1e-4 : 0.032
                for (level, (wanted, found)) in zip(levels, zip(fold.wanted, fold.found)) where !orFound || level != found {
                    let off: Double = abs(level - wanted)
                    let isNearer = off < abs(level - found) || found <= 0
                    guard off < slack, isNearer else { return false }
                }
                return true
            }
            /// The fold is through or had its time, or the user moved the volume from `position` first.
            func landed(_ fold: Pending, at position: Double? = nil) {
                let position = position ?? level
                pending = nil
                anchor(fold.gain, at: position)
                if fold.update { held = !fold.gain.isFinite && position > 0 }
                let silent = held || position <= 0
                kept = Kept(gain: silent ? kept?.gain : fold.gain.isFinite ? fold.gain : gain, silent: silent,
                            position: position, key: key)
            }
            var refuses: Bool { mac.outputs[output.device]?.refuses == true }
            var isSilent: Bool { readable && (muted || level <= 0) }
            /// Before another output takes over: a fold that hasn't shown counts as through, and what was muted or at 0 stays silent.
            func leave(isUnplugged: Bool = false) {
                defer { stale = [] }
                asking = nil
                let restedAt = !streaming && pending == nil && kept?.key == key ? level : nil
                defer {
                    if isSilent {
                        kept?.silent = true
                        if let restedAt { kept?.position = restedAt }
                    }
                }
                maybeJack = nil
                guard var fold = pending else { return }
                fold.isGone = isUnplugged && !isToZero(fold)
                left[key] = fold
                pending = nil
                let position = mean(fold.isGone ? fold.found : fold.wanted)
                if let db = mac.db(at: position, output.device, 1), position > 0, fold.gain.isFinite {
                    offset = AscMasterOffset(k_db: fold.gain - db, anchor_db: db)
                }
                kept = Kept(gain: fold.gain.isFinite ? fold.gain : kept?.gain, silent: fold.held || position <= 0,
                            position: position, key: key)
            }
            func endHold() {
                held = false
                pending?.held = false
                if streaming ? pending != nil : !isSilent, kept?.gain?.isFinite == true { kept?.silent = false }
            }
            /// Nothing streams: an output back at another level than it was left silent at was moved by the user.
            func reread() {
                guard !streaming, readable, let last = kept, last.silent, last.key == key, abs(last.position - level) > 1e-4 else { return }
                if let fold = left[key], isShown(fold) {   // AudioSync's own, as the output rounded it
                    kept?.position = level
                } else {
                    endHold()
                }
            }
            func moved(endsHold: Bool) {
                guard !refuses else { return }
                ceiling = nil
                if endsHold { endHold() }
                if streaming, pending == nil { keep() }
            }
            func arrived(_ wrote: Wrote, row: Double?) {
                ceiling = nil
                guard readable else {
                    if let kept {
                        if kept.key != nil { own = kept.silent ? -.infinity : min(0, kept.gain ?? -.infinity) }
                        held = kept.silent
                    }
                    fresh = false
                    return keep()
                }
                defer { folded.insert(output.uid) }
                let returned = left.removeValue(forKey: key)
                if let same = kept, same.key == key {
                    guard pending == nil else { return }
                    if var fold = returned, !isShown(fold) || fold.isGone {
                        fold.age = 0
                        early[key]?.age = 0
                        held = fold.held
                        guard !isShown(fold) else { return landed(fold) }
                        pending = fold
                        return keep()
                    }
                    held = same.silent && abs(same.position - level) <= 1e-4
                    // Turned down during the silence, the others come back at its level.
                    if held, level > 0, let last = same.gain, gain < min(0, last) - 1e-3 {
                        startsLower = true
                        kept?.gain = gain
                    }
                    return keep()
                }
                if kept == nil, fresh {
                    fresh = false
                    return keep()
                }
                let before = kept.map { min(0, $0.gain ?? -.infinity) } ?? own
                let update = kept == nil
                held = kept?.silent ?? (before == -.infinity && level > 0)
                if !wrote.isEmpty {
                    asking = nil
                    let fold = Pending(gain: before, update: update, held: kept?.silent ?? false, found: wrote.map(\.from), wanted: wrote.map(\.to),
                                       toZero: !before.isFinite && wrote.allSatisfy { $0.to == 0 })
                    for at in areOlder.indices.dropLast(wrote.count) where mac.waitingOn[at] == output.device { areOlder[at] = true }
                    early[key] = (Array((recent[key] ?? []).dropLast(wrote.count)), fold.wanted, 0)
                    if before.isFinite, mac.waiting <= wrote.count {   // no move of the user's is still on its way
                        let (foundDb, rowDb): (Double, Double) = (mac.db(at: mean(fold.found), output.device, 1) ?? 0, 60 * log10((row ?? 100) / 100))
                        ceiling = foundDb + before + rowDb
                    }
                    if isShown(fold) {
                        early[key] = nil
                    } else {
                        held = fold.held
                        pending = fold
                    }
                } else if var fold = returned, !isShown(fold) {
                    (fold.gain, fold.update, fold.held, fold.age) = (before, false, held, 0)
                    early[key]?.age = 0
                    pending = fold
                }
                if pending == nil { anchor(before) }
                keep()
                if kept?.silent == true, before.isFinite { kept?.gain = before }
            }

            // The events.
            func perform(_ name: String, _ allowed: Writes, _ run: () -> Void) -> Wrote {
                steps.append(name)
                let (before, wasSilent, found) = (mac.written.count, isSilent, levels)
                run()
                if levels != found { sinceMove = 0 }
                if wasSilent, !isSilent { sinceUnmute = 0 }
                ages += Array(repeating: 0, count: max(0, mac.waiting - ages.count))
                areOlder += Array(repeating: false, count: max(0, mac.waiting - areOlder.count))
                let wrote = mac.written[before...]
                recent[key, default: []] += wrote.map { (level: $0.to, channel: $0.channel, age: 0) }
                let fine: Bool
                switch allowed {
                case .none: fine = wrote.isEmpty
                case .fold: fine = wrote.isEmpty || !folded.contains(output.uid) && wrote.count <= levels.count
                    && wrote.allSatisfy { $0.to <= $0.from + 1e-9 }
                case .user: fine = wrote.count <= levels.count
                }
                if !fine { fail("wrote \(wrote.map { "\($0.from) to \($0.to)" })") }
                return wrote
            }
            func fail(_ what: String) { if problem == nil { problem = what } }
            /// Where the others were furthest over the law, and for how many of the mock's seconds they were over it.
            var worst: (others: Double, law: Double, step: Int)?
            var elapsed = 0.0
            var loudSince: Double?
            var loudFor = 0.0
            /// Under -100 dB nothing is heard.
            static func over(_ others: Double, _ law: Double) -> Double { others - max(law, -100) }
            func measure() {
                let others: Double = streaming ? 60 * log10(app.others / 100) : -.infinity
                let law: Double = streaming ? allowed : -.infinity
                let isLoud = others > -100 && others > law + 0.02
                if isLoud {
                    if loudSince == nil { loudSince = elapsed }
                    if let last = worst, Self.over(last.others, last.law) >= Self.over(others, law) { return }
                    worst = (others: others, law: law, step: steps.count)
                } else if let since = loudSince {
                    loudFor += elapsed - since
                    loudSince = nil
                }
            }
            func examine() {
                measure()
                guard streaming, problem == nil else { return }
                // What a held slider sends next is a move from the number it was taken at, or counts for nothing.
                let taken = slider
                let kDb = pending.map { $0.gain - levelDb } ?? offset.k_db
                slider = level > 0 && kDb.isFinite && pending.map(isToZero) != true ? (app.master.epoch, kDb) : nil
                if let taken, let slider, taken.epoch == slider.epoch, slider.kDb > taken.kDb + 0.02 {
                    fail("a held slider plays the others \(slider.kDb - taken.kDb) dB louder")
                }
                if stale.count == levels.count, abs(level - mean(real)) > 1e-3, abs(app.master.shown / 100 - mean(real)) < 1e-4 {
                    fail("the slider shows \(app.master.shown), from before the fold")
                }
                let others = 60 * log10(app.others / 100)
                if others > allowed + 0.02 { fail("the others at \(others) dB, the law gives \(allowed)") }
                if others < allowed - 0.02 { fail("the others only at \(others) dB, the law gives \(allowed)") }
                if let ceiling, !muted, level > 0 {
                    let row: Double = app.rows[output.uid] ?? 100
                    let here: Double = levelDb + 60 * log10(row / 100 * app.master.position(for: output.uid) / 100)
                    // Row 1 is the lowest there is; under -100 dB nothing is heard.
                    if here > max(ceiling, -100) + 0.02 { fail("the default output at \(here) dB, it was at \(ceiling)") }
                }
            }
            /// The Mac's volume or mute changed from `found`, by AudioSync's write or from outside.
            /// `passing`: the volume it really had, where that didn't count.
            func changed(from found: [Double], _ wasMuted: Bool, isHalf: Bool = false, passing: [Double]? = nil) {
                if levels != found { noteAsked() }
                // Another level than the fold's is the user's, unless the headphone jack says it brought it.
                if let fold = pending, levels != found {
                    let isMove = !isShown(fold, orFound: true)
                    if isMove, output.source == nil { landed(fold, at: isToZero(fold) ? 0 : mean(passing ?? found)) }
                    maybeJack = isMove && output.source != nil
                        ? (fold: fold.found, levels: levels, from: passing ?? fold.found, age: 0.0) : nil
                }
                if pending == nil, (abs(level - mean(found)) > 1e-4 && !isHalf) || (wasMuted && !muted) { endHold() }
                if let fold = pending {
                    if isShown(fold) {
                        early[key] = nil   // what was written before the one that shows never will
                        landed(fold)
                    }
                } else if streaming {
                    keep()
                }
                examine()
            }
            /// The volume shows what the app asked for, as near as an output rounds.
            func noteAsked() {
                if let to = asking?.position, abs(level - to) < 0.032 { asking?.shown = true }
            }
            func land(_ count: Int) {
                for _ in 0..<min(count, mac.waiting) {
                    let (wasMuted, found, was, toZero) = (muted, levels, real, app.master.shown == 0)
                    ages.removeFirst()
                    let isOlder = areOlder.removeFirst()
                    _ = perform("a write shows", .none) { mac.deliver(1) }
                    let moved = real.indices.filter { !was.indices.contains($0) || real[$0] != was[$0] }
                    if stale.isEmpty { counting = found }
                    // One at the very level the fold took counts as shown, also after a later move ended the wait (S502).
                    let isTheFolds = early[key].map { at in moved.allSatisfy { abs(real[$0] - at.fold[$0]) < 1e-9 } } ?? false
                    if isOlder, !isTheFolds { stale.formUnion(moved) } else { stale.subtract(moved) }
                    // One channel of two at 0 is a move to 0 half done.
                    let isHalf = toZero && level > 0 && zip(levels, found).allSatisfy { (now: Double, then: Double) in now == then || now == 0 }
                    changed(from: found, wasMuted, isHalf: isHalf)
                }
            }
            func pass(_ seconds: Double) {
                steps.append("\(seconds) s")
                for _ in 0..<Int(seconds / 0.25) {
                    elapsed += 0.25
                    ages = ages.map { $0 + 0.25 }
                    sinceUnmute += 0.25
                    sinceJack += 0.25
                    sinceMove += 0.25
                    if losesWrites, ages.first ?? 0 >= 2.5 {
                        mac.lose()
                        (ages, areOlder) = ([], [])
                    }
                    while ages.first ?? 0 >= 2.5 { land(1) }
                    _ = perform("time", .none) { app.timeOut(0.25) }
                    steps.removeLast()
                    asking?.age += 0.25
                    if let age = asking?.age, age >= 0.5 { asking = nil }
                    left = left.mapValues { var fold = $0; fold.age += 0.25; return fold }
                        .filter { $0.value.age < 5 || $0.value.isGone }
                    pending?.age += 0.25
                    // Away from an output nobody sees whether its writes showed.
                    recent[key] = recent[key]?.map { (level: $0.level, channel: $0.channel, age: $0.age + 0.25) }.filter { $0.age < 3.25 }
                    early = early.mapValues { (writes: $0.writes, fold: $0.fold, age: $0.age + 0.25) }
                    if let writes = early[key], writes.age >= 5 { outlast() }
                    early = early.filter { $0.value.age < 5 }
                    maybeJack?.age += 0.25
                    if let move = maybeJack, move.age >= 0.5 {
                        maybeJack = nil
                        if let fold = pending, fold.found == move.fold, levels == move.levels {
                            landed(fold, at: isToZero(fold) ? 0 : mean(move.from))
                            endHold()
                            if streaming { keep() }
                        }
                    }
                    if let fold = pending, fold.age >= 5 { landed(fold) }
                    examine()
                }
            }
            /// What was written before the fold stayed for good: it counts now, and no speaker moves with it.
            func outlast() {
                guard !stale.isEmpty else { return }
                let gain = heardGain
                stale = []
                if pending == nil, level > 0, let gain { anchor(gain) }
                if pending == nil, streaming { keep() }
            }
            /// The others' gain at the last position above 0.
            var heardGain: Double? { held || level <= 0 ? kept?.gain : gain }
            /// On an output with whole steps a write from before the fold can't be told from the fold's.
            func clear(_ next: SystemMaster.Output) {
                guard mac.outputs[next.device]?.steps != nil, !folded.contains(next.uid), mac.waitingOn.contains(next.device) else { return }
                land(.max)
                pass(0.25)
            }
            /// The app would take `next` for one of its own writes, as near as an output rounds.
            func blurs(_ next: [Double]) -> Bool {
                let own = (early[key]?.writes ?? []) + (stale.isEmpty && mac.waiting == 0 ? [] : recent[key] ?? [])
                return own.contains { $0.channel < next.count && abs(next[$0.channel] - $0.level) < 0.07 }
            }
            func start() {
                clear(output)
                let row = app.rows[output.uid]
                let wrote = perform("start", .fold) { app.master.start(output) }
                streaming = true
                arrived(wrote, row: row)
            }
            func stop() {
                if sinceJack < 0.75 { pass(0.75) }   // a move just after the jack may still be the new source's
                // A lower level asked for last counts, though the Mac doesn't show it yet (S506).
                let (had, asked) = (kept, asking)
                if let to = asked?.position, readable, pending == nil, !held, let db = mac.db(at: to, output.device, 1) {
                    if to > 0 { kept?.gain = min(had?.gain ?? .infinity, gain(at: db)) } else { kept?.silent = true }
                }
                _ = perform("stop", .none) { app.master.stop() }
                // One the Mac has shown counts no more, unless it was there before a write still on its way, as only the app knows.
                if let asked, asked.shown {
                    let saved: Double = app.kept.last?.gainDb ?? 0, least: Double = kept?.gain ?? 0
                    let isQuieter: Bool = asked.position > 0 ? abs(saved - least) < 0.02 : app.kept.last?.silent == true
                    if !isQuieter { kept = had }
                }
                streaming = false
                ceiling = nil
            }
            func go(to next: SystemMaster.Output) {
                if streaming { clear(next) }
                let row = app.rows[next.uid]
                leave()
                output = next
                learn()
                let wrote = perform("output \(next.uid) \(next.source ?? 0)", streaming ? .fold : .none) { app.master.follow(next) }
                if streaming || (!readable && kept?.key != nil) { arrived(wrote, row: row) }
                reread()
            }
            func settle() {
                land(.max)
                pass(5.25)
            }
            func restart() {
                if streaming { stop() }
                settle()
                steps.append("restart")
                app = app.relaunched()
                (pending, left, slider) = (nil, [:], nil)
                app.master.follow(output)
                reread()
            }
            func set(_ level: Double, _ source: MasterSource) {
                guard readable else {
                    steps.append("own master \(level)")
                    app.inApp = level
                    own = 60 * log10(level / 100)
                    held = false
                    app.master.inAppMoved()
                    if kept != nil, kept?.key == nil { keep() }
                    return
                }
                let endsHold = level > 0 || source != .mute
                if endsHold, var made = mac.outputs[output.device] {
                    volume(level / 100, &made)
                    guard !blurs(channels(made)) else { return }
                }
                // The unmute shows before the volume moves, so the others had that level for a moment.
                if muted, !refuses, pending == nil, endsHold, streaming, self.level > 0, kept?.gain == nil { kept?.gain = min(0, gain) }
                let wrote = perform("\(source.rawValue) \(level)", .user) { _ = app.master.set(level, by: source) }
                if endsHold || !wrote.isEmpty { asks(wrote) }
                if endsHold { overtake() }
                moved(endsHold: endsHold)
            }
            func asks(_ wrote: Wrote) {
                asking = wrote.isEmpty ? nil : (position: mean(wrote.map(\.to)), age: 0, shown: false)
                noteAsked()
            }
            /// The user set a level: a fold not shown yet gives way to it, except one to 0.
            func overtake() {
                if let fold = pending, !refuses, !isToZero(fold) { landed(fold, at: mean(fold.found)) }
            }
            func unmute() {
                guard readable else { return }
                let raises = !muted && MasterMute.isMuted(app.master.shown)
                let endsHold = muted || raises
                if raises, early[key]?.writes.isEmpty == false { return }   // to a level this can't foresee
                let wrote = perform("unmute", .user) { app.master.unmute() }
                if raises {
                    asks(wrote)
                    overtake()
                }
                moved(endsHold: endsHold)
            }
            func outside(_ name: String, _ edit: (inout FakeMac.Output) -> Void) {
                guard var made = mac.outputs[output.device] else { return }
                edit(&made)
                let moves = channels(made) != real
                guard !moves || !blurs(channels(made)) else { return }
                let (wasMuted, found, was, gain) = (muted, levels, real, heardGain)
                // Back to the level that counts is no move: nothing tells it from an older write that has shown.
                let passing = moves && !stale.isEmpty && mean(was) > 0 && channels(made) != found ? was : nil
                _ = perform(name, .none) { mac.change(output.device, edit) }
                ceiling = nil
                if moves { stale = [] }
                if let passing, let gain, pending == nil { anchor(gain, at: mean(passing)) }
                changed(from: found, wasMuted, passing: passing)
            }
            /// What macOS's own slider does: the channels move together.
            func volume(_ position: Double, _ made: inout FakeMac.Output) {
                let round = { [steps = made.steps] (value: Double) in steps.map { (value * $0).rounded() / $0 } ?? value }
                guard let balance = balances[key], let top = balance.max() else { return made.position = round(position) }
                let factor = min(position * 2 / (balance[0] + balance[1]), 1 / top)
                made.channels = [1: round(balance[0] * factor), 2: round(balance[1] * factor)]
            }
            func rebalance() {
                guard levels.count > 1 else { return }
                settle()
                let next = [0.3 + 0.7 * random.next(), 0.3 + 0.7 * random.next()]
                outside("balance \(next)") { made in
                    let round = { [steps = made.steps] (value: Double) in steps.map { (value * $0).rounded() / $0 } ?? value }
                    made.channels = [1: round(next[0]), 2: round(next[1])]
                }
                balances[key] = levels
            }
            /// AudioSync is killed and starts again; what it wrote last still arrives.
            func kill() {
                steps.append("kill")
                let wasSilent = isSilent
                let (silent, position) = (kept?.silent, pending == nil ? kept?.position : nil)
                leave()
                if let position { kept?.position = position }
                if wasSilent, let silent { kept?.silent = silent }
                if kept?.gain == -.infinity {
                    kept?.gain = nil
                    kept?.silent = true
                }
                (streaming, ceiling, slider) = (false, nil, nil)
                app = app.relaunched()
                mac.deliver()
                (ages, areOlder, early, stale) = ([], [], [:], [])
                held = kept?.silent ?? false
                app.master.follow(output)
                reread()
                left = [:]
            }
            /// The default output goes, and macOS picks another, in any order of notices.
            func unplug() {
                guard readable, let real = mac.outputs[output.device] else { return }
                let others = outputs.filter { $0.uid != output.uid }
                let next = others[random.below(others.count)]
                if streaming { clear(next) }
                leave(isUnplugged: true)
                let (old, order) = (output, random.below(4))
                unplugged[old.uid] = real
                mac.outputs[old.device] = nil
                output = SystemMaster.Output(uid: "none", device: 99)
                if order == 1 { mac.change(old.device) { _ in } }
                _ = perform("unplug \(old.uid), order \(order)", .none) {
                    if order > 1 { app.master.follow(order == 2 ? nil : old) }
                }
                if order > 1, streaming || (order == 3 && kept?.key != nil) { arrived([], row: nil) }
                if order > 1 { examine() }
                go(to: next)
            }
            func replug() {
                for (uid, real) in unplugged {
                    let device: AudioDeviceID = uid == "built-in" ? 41 : 52
                    steps.append("replug \(uid)")
                    mac.outputs[device] = real
                    if random.chance(0.5) { mac.outputs[device]?.muted = false }
                }
                unplugged = [:]
            }
            /// What macOS could play to now.
            var outputs: [SystemMaster.Output] {
                let all = [SystemMaster.Output(uid: "built-in", device: 41, source: mac.outputs[41]?.source),
                           SystemMaster.Output(uid: "headphones", device: 52), SystemMaster.Output(uid: "hdmi", device: 63)]
                return all.filter { mac.outputs[$0.device] != nil }
            }
            /// Headphones go in or out: the source and its volume change in either order.
            func jack() {
                guard hasJack, output.uid == "built-in", let old = output.source, let parked = mac.parked[3 - old],
                      let real = mac.outputs[41] else { return }
                if early[key]?.writes.isEmpty == false { settle() }
                let order = random.below(5)
                // A move just before the source changes can't be told from the volume the new source brings.
                let same = {
                    guard let parked = self.mac.parked[3 - old], let real = self.mac.outputs[41] else { return false }
                    return parked.channels == real.channels && (!real.channels.isEmpty || parked.position == real.position)
                }
                // Nor can one on its way to the new source's volume; the app then takes the quieter of the two.
                let next = real.channels.isEmpty ? parked.position : mean(Array(parked.channels.values))
                let isNear = { (position: Double) -> Bool in abs(position - next) < 0.04 }
                var looksAsked = mac.waiting > 0 && next < level && isNear(app.master.shown / 100)
                if let pending, isNear(mean(pending.wanted)) { looksAsked = true }
                if (order >= 3 && sinceMove < 0.75) || (order >= 2 && mac.waiting > 0) || same() || looksAsked {
                    land(.max)
                    pass(0.75)
                }
                // Nor can the user's own unmute just before it be told from the new source's.
                let mayUnmute = mac.waiting > 0 && (isSilent || held)
                if mayUnmute { land(.max) }
                if mayUnmute || sinceUnmute < 0.75 { pass(0.75) }
                guard let parked = mac.parked[3 - old], let real = mac.outputs[41] else { return }
                let (isUnclear, remutes) = (same() || isSilent || held || !streaming, random.chance(muted ? 0.5 : 0.2))
                let restedAt = !streaming && pending == nil && kept?.key == key ? level : nil
                leave()
                let last = kept
                let swapVolume = { (made: inout FakeMac.Output) in
                    made.position = parked.position
                    made.channels = parked.channels
                    if remutes { made.muted.toggle() }
                }
                let toMute = muted != remutes   // the mute the new source has
                var leftSilent = false
                output.source = 3 - old
                _ = perform("jack \(3 - old), order \(order)", .none) {
                    mac.parked[old] = (real.position, real.channels)
                    switch order {
                    case 0:
                        mac.change(41) { swapVolume(&$0); $0.source = 3 - old }
                    case 1:
                        mac.outputs[41]?.source = 3 - old
                        if var made = mac.outputs[41] { swapVolume(&made); mac.outputs[41] = made }
                        app.master.follow(output)
                    case 2:
                        mac.change(41, swapVolume)
                        mac.outputs[41]?.source = 3 - old
                        app.master.follow(output)
                    case 3:
                        mac.outputs[41]?.source = 3 - old
                        app.master.follow(output)
                        mac.change(41, swapVolume)
                    default:   // the source, the mute and each channel one by one, in any order
                        var parts: [(inout FakeMac.Output) -> Void] = [{ $0.source = 3 - old }, { $0.muted = toMute }]
                        if real.channels.isEmpty { parts.append { $0.position = parked.position } }
                        for (element, level) in parked.channels { parts.append { $0.channels[element] = level } }
                        var at = Array(parts.indices).sorted()
                        while !at.isEmpty {
                            let next = at.remove(at: random.below(at.count))
                            steps.append("part \(next)")
                            if next == 0 { leftSilent = isSilent }
                            mac.change(41, parts[next])
                        }
                    }
                }
                learn()
                kept = last
                if leftSilent || (order == 2 && isSilent) {   // its volume came first, so the output left counts as silent
                    kept?.silent = true
                    if let restedAt { kept?.position = restedAt }
                }
                if streaming { arrived([], row: nil) }
                examine()
                sinceJack = 0
                // On a source at 0 the next raise can be the jack's own volume arriving, so it counts only later.
                if isUnclear || held || isSilent || order == 2 || order == 4 { pass(0.75) }
                reread()
            }

            func run() -> String? {
                for _ in 0..<30 where problem == nil {
                    switch random.below(20) {
                    case 0, 1, 2: if !streaming { start() }
                    case 3: if streaming { stop() }
                    case 4: if random.chance(0.3) { restart() }
                    case 5, 6: set(random.chance(0.1) ? 0 : (1 + 99 * random.next()).rounded(), random.chance(0.5) ? .slider : .key)
                    case 7: if readable { set(0, .mute) }
                    case 8: unmute()
                    case 9, 10:
                        guard readable else { continue }
                        let to = random.chance(0.15) ? 0 : random.next()
                        outside("macOS \(to)") { self.volume(to, &$0) }
                    case 11: if readable { outside("macOS mute") { $0.muted.toggle() } }
                    case 12: rebalance()
                    case 13: jack()
                    case 14:
                        let next = outputs[random.below(outputs.count)]
                        if next.uid != output.uid { go(to: next) }
                    case 15: land(1 + random.below(2))
                    case 16: if unplugged.isEmpty { unplug() } else { replug() }
                    case 17:
                        steps.append("\(output.uid) refuses \(!refuses)")
                        mac.outputs[output.device]?.refuses.toggle()
                    case 18: if random.chance(0.3) { kill() }
                    default: pass([0.25, 0.5, 1, 3.5][random.below(4)])
                    }
                    examine()
                }
                land(.max)
                pass(5.25)
                mac.outputs[output.device]?.refuses = false
                if let balance = balances[key], problem == nil {
                    set(45, .slider)
                    land(.max)
                    let share = 0.9 / (balance[0] + balance[1])
                    // Half of the coarsest step off where it rounds, and as much where the balance changed by less than that.
                    if zip(levels, balance).contains(where: { (level: Double, part: Double) in abs(level - part * share) > 0.065 }) {
                        fail("the channels at \(levels), the user's balance was \(balance)")
                    }
                }
                return problem
            }
        }
        let sequences = 66_000
        var (red, loud, quiet) = (0, 0, 0)
        var loudest: [(over: Double, line: String)] = []
        for seed in 1...UInt64(sequences) {
            autoreleasepool { () -> Void in
                let sequence = Sequence(seed: seed)
                let problem = sequence.run()
                if let since = sequence.loudSince { sequence.loudFor += sequence.elapsed - since }
                guard problem != nil || sequence.worst != nil else { return }
                red += 1
                var said = "seed \(seed): "
                if let worst = sequence.worst {
                    loud += 1
                    let over = Sequence.over(worst.others, worst.law)
                    said += String(format: "%.1f dB TOO LOUD (the others at %.1f dB, the law %.1f) from step %d on, %.2f s of the mock's time",
                                   over, worst.others, worst.law, worst.step, sequence.loudFor)
                    loudest.append((over: over, line: said))
                } else {
                    quiet += 1
                    said += "not too loud"
                }
                print("\(said); first red: \(problem ?? "none"), after \(sequence.steps.joined(separator: "; "))")
            }
        }
        print("\nThe 40 loudest:")
        for order in loudest.sorted(by: { $0.over > $1.over }).prefix(40) { print(order.line) }
        print("\n\(sequences) random orders: \(red) red, \(loud) of them with the others too loud, \(quiet) not")
    }
}

print("\(failedChecks) of the fixed steps failed")
