// Random orders of what the user does on the Mac, played through the app's own level decisions: `Tests/run-tests.sh`
// copies those functions out of the app's sources, and this file stands in for Core Audio, the engine and the network.
import AppKit
import CAudioSyncCore
import CoreAudio
import Foundation

// MARK: Time

/// The stand-in that lies in this run, to show that a scene notices (Tests/orders-in-094.sh); none otherwise.
let lie = Foundation.ProcessInfo.processInfo.environment["ORDERS_LIE"] ?? ""

final class Clock {
    private(set) var now = 1000.0
    private var waiting: [(due: Double, number: Int, run: () -> Void)] = []
    private var number = 0
    @discardableResult
    func after(_ seconds: Double, _ run: @escaping () -> Void) -> Int {
        number += 1
        waiting.append((due: now + max(0, seconds), number: number, run: run))
        return number
    }
    /// Runs item `number` now; everything else stays where it is.
    func early(_ number: Int) {
        guard let index = waiting.firstIndex(where: { $0.number == number }) else { return }
        waiting.remove(at: index).run()
    }
    func isWaiting(_ number: Int) -> Bool { waiting.contains { $0.number == number } }
    func clear() { waiting = [] }
    /// `pass`, with all that waits now but item `number` due as much later.
    func holds(_ seconds: Double, but number: Int?, _ check: () -> Void) {
        for index in waiting.indices where waiting[index].number != number { waiting[index].due += seconds }
        pass(seconds, check)
    }
    /// Runs what falls due within `seconds`; `check` runs once nothing more is due at that moment.
    func pass(_ seconds: Double, _ check: () -> Void) {
        let end = now + seconds
        while let next = waiting.indices.min(by: { (waiting[$0].due, waiting[$0].number) < (waiting[$1].due, waiting[$1].number) }),
              waiting[next].due <= end {
            let item = waiting.remove(at: next)
            now = max(now, item.due)
            item.run()
            if !waiting.contains(where: { $0.due <= now }) { check() }
        }
        now = end
    }
}

struct Dice {
    private var state: UInt64
    init(_ seed: UInt64) { state = seed }
    mutating func next() -> UInt64 {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }
    mutating func unit() -> Double { Double(next() >> 11) / Double(1 << 53) }
    mutating func below(_ count: Int) -> Int { Int(next() % UInt64(count)) }
    mutating func between(_ low: Double, _ high: Double) -> Double { low + (high - low) * unit() }
    /// 1 to 100.
    mutating func position() -> Double { Double(1 + below(100)) }
}

// MARK: The Mac

final class Mac {
    struct Output {
        var id: AudioDeviceID
        let uid: String, name: String
        let transport: UInt32
        var hasVolume = true
        var level: [UInt32: Double]
        /// What the headphone jack changes on an output that keeps its UID.
        var source: UInt32 = 0
        var muted = false
        var listed = true
        /// It answers when its volume is read.
        var readable = true
        /// Its next start is refused; its volume can be read again after that.
        var refuses = false
        /// The outputs a Multi-Output Device plays on.
        var parts: [String] = []
        var port: String { "\(uid)/\(source)" }
        var position: Double { level[source] ?? 0.5 }
    }
    let clock = Clock()
    var dice = Dice(0)
    var outputs: [Output] = []
    var defaultUID = "built-in"
    var listeners: [AudioDeviceID: [DeviceVolumeControl: () -> Void]] = [:]
    /// The app wrote a volume.
    var wrote: (_ uid: String, _ level: Double) -> Void = { _, _ in }

    func index(of uid: String) -> Int? { outputs.firstIndex { $0.uid == uid } }
    func index(on device: AudioDeviceID) -> Int? { outputs.firstIndex { $0.id == device && $0.listed } }
    func output(_ uid: String) -> Output? { index(of: uid).map { outputs[$0] } }
    var listedDefault: Output? { output(defaultUID).flatMap { $0.listed ? $0 : nil } }
    func told(_ device: AudioDeviceID) {
        if lie != "reports withheld" { listeners[device]?.values.forEach { $0() } }
    }

    /// How loud full scale is there.
    func loudness(_ uid: String) -> Double {
        guard let output = output(uid), output.listed else { return 0 }
        guard output.hasVolume else { return 1 }
        return output.muted ? 0 : Mac.loudness(at: output.position)
    }
    static func loudness(at position: Double) -> Double { position <= 0 ? 0 : pow(10, -64 * (1 - position) / 20) }
}

var mac = Mac()
/// The starts refused with the volume unreadable so far.
var refusals = 0

final class MacVolumes {
    func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool {
        mac.index(on: device).map { mac.outputs[$0].hasVolume } == true && control.element == kAudioObjectPropertyElementMain
    }
    func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? {
        guard isSettable(device, control), let index = mac.index(on: device) else { return nil }
        if control.part == .volume { return mac.outputs[index].readable ? mac.outputs[index].position : nil }
        return mac.outputs[index].muted ? 1 : 0
    }
    func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
        guard isSettable(device, control), let index = mac.index(on: device) else { return OSStatus(kAudioHardwareBadDeviceError) }
        // macOS reports a change, not a set to what already stands there.
        let was = mac.outputs[index]
        if control.part == .volume {
            mac.outputs[index].level[was.source] = value
            mac.wrote(was.uid, value)
        } else {
            mac.outputs[index].muted = value > 0.5
        }
        if was.position != mac.outputs[index].position || was.muted != mac.outputs[index].muted || lie == "one report too many" { mac.told(device) }
        return OSStatus(kAudioHardwareNoError)
    }
}

/// The outputs' volumes for the rows, with Core Audio's reports of each change.
final class HeardVolumes: DeviceVolumeAccess {
    private let volumes = MacVolumes()
    func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool { volumes.isSettable(device, control) }
    func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? { volumes.read(device, control) }
    func preferredStereoChannels(_ device: AudioDeviceID) -> [AudioObjectPropertyElement]? { nil }
    func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
        volumes.write(device, control, value)
    }
    func listen(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ changed: @escaping () -> Void) -> Bool {
        mac.listeners[device, default: [:]][control] = changed
        return true
    }
    func stopListening(_ device: AudioDeviceID, _ control: DeviceVolumeControl) { mac.listeners[device]?[control] = nil }
}

final class MacDevices {
    func allOutputDevices() -> [AudioDevices.Device] {
        mac.outputs.filter { $0.listed || lie == "list" }.map { AudioDevices.Device(id: $0.id, name: $0.name, uid: $0.uid, transport: $0.transport) }
    }
    func defaultOutputDevice() -> AudioDevices.Device? { allOutputDevices().first { $0.uid == mac.defaultUID } }
}

// MARK: The engine

/// Starts, stops, fades and the tap as `StreamEngine` times them (S186, S461, S491); it plays nothing.
final class OrderEngine: LocalOutputEngine {
    struct Renderer {
        let device: AudioObjectID
        var gain: Double
        var started = false
        let number: Int
    }
    struct Leaving {
        let uid: String
        let number: Int
        let gain: Double
    }
    var renderers: [String: Renderer] = [:]
    var leaving: [Leaving] = []
    var isRunning = false, isStarting = false
    enum StartEnds { case opens, fails, never }
    /// For a scene: how its starts end.
    var startEnds = StartEnds.opens
    var tapOpen = false, tapSilent = false
    var onOutputGone: (String, OutputLoss) -> Void = { _, _ in }
    var onOutputStarted: () -> Void = {}
    var onSourceSilenced: () -> Void = {}
    private var number = 0
    private(set) var stopping: (number: Int, finish: () -> Void)?
    /// The clock's item that ends the fade.
    private(set) var fadeItem: Int?
    private var starting = 0
    var stops = 0
    /// The Mac's own output has its own sound.
    var originalPlays: Bool { !tapOpen || !tapSilent }

    var silencesSource = true {
        didSet {
            guard isRunning, silencesSource != tapSilent else { return }
            let silent = silencesSource, mine = starting
            mac.clock.after(0) { [weak self] in
                guard let self, self.isRunning, self.starting == mine, self.tapSilent != silent else { return }
                self.tapSilent = silent
                if silent { self.onSourceSilenced() }
            }
        }
    }
    var activeOutputUIDs: [String] { renderers.keys.sorted() }
    var startedOutputUIDs: [String] { renderers.filter { $0.value.started }.keys.sorted() }
    func outputNumber(_ uid: String) -> Int { renderers[uid]?.number ?? 0 }

    func start(_ started: @escaping () -> Void, failed: @escaping () -> Void = {}) {
        starting += 1
        isStarting = true
        let start = walk.startBegins(drawn: mac.dice.between(0.05, 0.5)), began = mac.clock.now
        guard startEnds != .never else { return }
        open(starting, after: lie == "start" ? 3 : start.seconds, {
            walk.startOpened(start.number, after: mac.clock.now - began)
            started()
        }, failed: failed)
    }
    private func open(_ mine: Int, after seconds: Double, _ started: @escaping () -> Void, failed: @escaping () -> Void) {
        mac.clock.after(seconds) { [weak self] in
            guard let self, self.isStarting, self.starting == mine else { return }
            // A start waits for the fades of the stop before it.
            guard self.stopping == nil else { return self.open(mine, after: 0.05, started, failed: failed) }
            self.isStarting = false
            guard self.startEnds != .fails else { return failed() }
            self.isRunning = true
            self.tapOpen = true
            self.tapSilent = self.silencesSource
            started()
        }
    }
    /// As macWillSleep: a start still opening ends.
    func sleeps() { isStarting = false }
    /// A Stop that is not the app's, which puts no volume back as its fade ends.
    func stopsBare() {
        bare = true
        stop()
        bare = false
    }
    private var bare = false
    func stop(putBackVolumes: @escaping () -> Void = {}) {
        guard isRunning else {
            isStarting = false
            return
        }
        isRunning = lie == "engine"
        stops += 1
        number += 1
        let mine = number, stopped = walk.stopBegins(), putsBack = !bare
        leaving += renderers.map { Leaving(uid: $0.key, number: mine, gain: $0.value.gain) }
        renderers = [:]
        let finish: () -> Void = { [weak self] in
            guard let self, self.stopping?.number == mine else { return }
            self.stopping = nil
            self.leaving = []
            if putsBack { walk.fadeEnds(stopped) }
            putBackVolumes()
            walk.ownSoundReturns()
            self.tapOpen = false
        }
        stopping = (number: mine, finish: finish)
        let drawn = mac.dice.between(0.02, 0.5)
        fadeItem = mac.clock.after(walk.fades(drawn: drawn), finish)
    }
    func finishStopping() {
        stopping?.finish()
        leaving = []
    }
    /// A restart's start opens in the turn it is asked in.
    func goesOn() {
        isRunning = true
        tapOpen = true
        tapSilent = silencesSource
    }
    func attachOutput(uid: String, device: AudioObjectID, delayMs: Double, gain: Double) throws {
        if let index = mac.index(of: uid), mac.outputs[index].refuses {
            mac.outputs[index].refuses = false
            mac.outputs[index].readable = true
            refusals += 1
            throw OutputRenderer.StartFailure.deviceDidNotStart(OSStatus(kAudioHardwareBadDeviceError))
        }
        number += 1
        let mine = number
        renderers[uid] = Renderer(device: device, gain: gain, number: mine)
        mac.clock.after(walk.draws("\(uid) starting", 0.02, 0.4)) { [weak self] in
            guard let self, self.renderers[uid]?.number == mine else { return }
            self.renderers[uid]?.started = true
            self.onOutputStarted()
        }
    }
    func detachOutput(uid: String) { detachOutputs(uids: [uid]) }
    func detachOutputs(uids: [String]) { detachOutputs(uids: uids, keepingLeads: false) }
    func detachOutputs(uids: [String], keepingLeads: Bool) {
        for uid in uids {
            guard let renderer = renderers.removeValue(forKey: uid) else { continue }
            leaving.append(Leaving(uid: uid, number: renderer.number, gain: renderer.gain))
            mac.clock.after(walk.draws("\(uid)'s own fade", 0.02, 0.5)) { [weak self] in
                self?.leaving.removeAll { $0.number == renderer.number && $0.uid == uid }
            }
        }
    }
    func setGain(uid: String, g: Double) { renderers[uid]?.gain = g }
    /// Its device went away.
    func lost(_ uid: String) {
        leaving.removeAll { $0.uid == uid }
        guard renderers.removeValue(forKey: uid) != nil else { return }
        onOutputGone(uid, .deviceGone)
    }
}

// MARK: The app around the copied functions

extension AppDelegate {
    /// As SyncEngine's handleInterruption and the app's `onInterrupted`: the engine stops by itself, with no volume to put back, then `stopEngine`.
    func captureLost() {
        guard engine.isRunning else { return }
        engine.stopsBare()
        stopEngine(.captureLost)
        refreshStreamingViews()
    }
    /// The session ends and goes on by itself, which is no Stop: in one turn when the source changes (`wait` 0), or `wait` after the app played
    /// from quit, the first `refused` tries failing 0.5 s apart. The old tap's device leaves the list 0.06 s after the end.
    func restart(after wait: Double, refused: Int) {
        guard engine.isRunning else { return }
        engine.stop()
        let ended = engine.stops
        mac.clock.after(0.06) { [weak self] in self?.devicesChanged() }
        let goOn: () -> Void = { [weak self] in
            guard let self, !self.engine.isRunning, !self.engine.isStarting, self.engine.stops == ended else { return }
            self.engine.goesOn()
            self.syncLocalOutputs(origin: .automatic)
            self.refreshStreamingViews()
        }
        guard wait > 0 else {
            engine.finishStopping()
            return goOn()
        }
        for number in 0..<refused { mac.clock.after(wait + 0.5 * Double(number)) { [weak self] in self?.refreshStreamingViews() } }
        mac.clock.after(wait + 0.5 * Double(refused), goOn)
    }
}

/// The app's own type, where `AppDelegate` below has a stand-in of that name.
typealias AppAudioDevices = AudioDevices

final class AppModel {
    struct Actions {
        var setMaster: (Double, MasterSource) -> Void = { _, _ in }
        var unmuteMac: () -> Void = {}
        var saveMasterUnmute: (Double) -> Void = { _ in }
    }
    var actions = Actions()
    var notices = NoticeList()
    var master: Double = 100 {
        didSet { if masterOutput == nil { masterUnmute.moved(master) } }
    }
    var masterSilence: MasterSilence?
    var masterOutput: String?
    var masterUnmute = MasterUnmute() {
        didSet { if masterUnmute.unmuteTo != oldValue.unmuteTo { actions.saveMasterUnmute(masterUnmute.unmuteTo) } }
    }
    func pressTrack(_ direction: TrackSlide.Direction?) {}
}

/// The names in here stand before the app's own in the copied functions.
final class AppDelegate: NSObject {
    typealias Keys = AppSettings.Keys

    enum AudioDevices {
        typealias Device = AppAudioDevices.Device
        typealias ListedThisSession = AppAudioDevices.ListedThisSession
        static func subDeviceUIDs(of id: AudioDeviceID) -> [String] { mac.index(on: id).map { mac.outputs[$0].parts } ?? [] }
        static func outputDataSource(of id: AudioDeviceID) -> UInt32? { mac.index(on: id).map { mac.outputs[$0].source } }
    }
    struct VTime {
        let after: Double
        static func now() -> VTime { VTime(after: 0) }
        static func + (time: VTime, seconds: Double) -> VTime { VTime(after: time.after + seconds) }
    }
    enum DispatchQueue {
        struct Queue {
            func async(execute run: @escaping () -> Void) { mac.clock.after(0, run) }
            func asyncAfter(deadline: VTime, execute run: @escaping () -> Void) { mac.clock.after(deadline.after * (lie == "clock" ? 2 : 1), run) }
        }
        static let main = Queue()
    }
    struct ProcessInfo {
        static let processInfo = ProcessInfo()
        var systemUptime: Double { mac.clock.now }
        var environment: [String: String] { [:] }
    }
    /// The master's reader; it never reports a change, which would wait on the real main queue.
    final class CoreAudioDeviceVolumeAccess: SystemVolumeAccess {
        private let volumes = MacVolumes()
        func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool { volumes.isSettable(device, control) }
        func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? { volumes.read(device, control) }
        func preferredStereoChannels(_ device: AudioDeviceID) -> [AudioObjectPropertyElement]? { nil }
        func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
            volumes.write(device, control, value)
        }
        func listen(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ changed: @escaping () -> Void) -> Bool { true }
        func stopListening(_ device: AudioDeviceID, _ control: DeviceVolumeControl) {}
        func readDb(_ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? {
            mac.index(on: device).map { -64 * (1 - mac.outputs[$0].position) }
        }
        func dataSource(_ device: AudioDeviceID) -> UInt32? { mac.index(on: device).map { mac.outputs[$0].source } }
        func db(at scalar: Double, _ device: AudioDeviceID, _ element: AudioObjectPropertyElement) -> Double? { -64 * (1 - scalar) }
    }
    final class VolumeKeyTap {
        let deliver: (VolumeKeys.Key) -> Void
        init?(deliver: @escaping (VolumeKeys.Key) -> Void, observe: @escaping (TrackSlide.MediaKey) -> Void) {
            self.deliver = deliver
        }
        func stop() {}
    }
    struct LevelPopup { func show(_ level: Double) {} }
    struct Calibration {
        var soloUID: String?
        var localSolo: String?
        func silences(airPlay id: String) -> Bool { false }
    }
    final class EqualizerSettings {
        var settings = Equalizer.Settings()
        func set(_ new: Equalizer.Settings) { settings = new }
    }

    /// The AirPlay sender: each speaker's level from its own and its zone's volume, and the master on the stream.
    final class NativeAirPlay {
        var model = NativeAirPlayModel()
        var own: [String: Double] = [:], zones: [String: Double] = [:], level: [String: Double] = [:]
        var master = 100.0
        private func send(_ id: String) {
            if let volume = own[id] { level[id] = min(100, volume * (zones[id] ?? 100) / 100) }
        }
        func add(_ id: String, volume: Double) {
            model.added(id)
            own[id] = volume
            send(id)
            arrive(id, after: walk.draws("\(id) joining", 0.3, 2))
        }
        func arrive(_ id: String, after seconds: Double) {
            mac.clock.after(seconds) { [weak self] in
                guard let self, let state = self.model.states[id], state != .playing, !walk.away.contains(id) else { return }
                app?.speakerState(id, .playing)
            }
        }
        func remove(_ id: String) {
            model.removed(id)
            own[id] = nil
            level[id] = nil
        }
        func setDeviceLevel(_ id: String, own volume: Double, level new: Double) {
            guard own[id] != nil else { return }
            own[id] = volume
            level[id] = new
        }
        func setMaster(_ new: Double) { master = new }
        func setZones(_ new: [String: Double], own volumes: [String: Double] = [:]) {
            let moved = Set(zones.keys).union(new.keys).filter { zones[$0] != new[$0] }
            zones = new
            for (id, volume) in volumes where own[id] != nil { own[id] = volume }
            moved.union(volumes.keys).forEach { send($0) }
        }
        func switchedOff(_ id: String) {}
        func demandSwitchedOn(_ id: String) {}
        func demandTaken(_ id: String) {}
    }

    /// The Cast sender with its one device, which answers one level at a time, late; of those waiting the newest goes.
    final class CastSender {
        var master = 100.0
        private(set) var attempt: UInt64 = 0
        private(set) var live = false
        private var asks: UInt64 = 0
        private var sending = false, next: (level: Double, ask: UInt64)?
        var settled: Bool { !sending && next == nil }
        func setMaster(_ new: Double) { master = new }
        func startSession(_ id: String, level: Double?, muted: Bool, completion: @escaping (UInt64, Int32) -> Void) {
            attempt = walk.nextAttempt()
            let mine = attempt
            live = true
            sending = true
            next = nil
            mac.clock.after(walk.draws("the TV's answer", 0.01, 0.1)) { completion(mine, 0) }
            mac.clock.after(walk.draws("the TV's session", 0.3, 1.5)) { [weak self] in
                guard let self, self.live, self.attempt == mine else { return }
                walk.castFound = walk.castLevel
                if let level = self.next?.level ?? level { walk.castLevel = level }
                self.next = nil
                self.sending = false
                app?.castEventsArrived([.started(attempt: mine, format: 0), self.status(mine), .playing(attempt: mine)])
            }
        }
        private func status(_ attempt: UInt64) -> CastEvent {
            .volume(attempt: attempt, CastVolume(level: walk.castLevel, muted: false, fixed: false))
        }
        func stopSession() {
            if !settled { walk.castAskLost = true }
            live = false
            sending = false
            next = nil
        }
        func setVolume(_ level: Double, asked: @escaping (UInt64) -> Void) {
            asks += 1
            let ask = asks, mine = attempt
            mac.clock.after(0) { asked(ask) }
            if let old = next {
                mac.clock.after(0) { app?.castEventsArrived([.volumeUnanswered(attempt: mine, level: old.level, ask: old.ask)]) }
            }
            guard live else { return }
            next = (level: level, ask: ask)
            send()
        }
        private func send() {
            guard live, !sending, let new = next else { return }
            next = nil
            sending = true
            let mine = attempt
            mac.clock.after(walk.draws("the TV's level", 0.02, 0.3)) { [weak self] in
                guard let self, self.live, self.attempt == mine else { return }
                walk.castLevel = new.level
                self.sending = false
                app?.castEventsArrived([self.status(mine)])
                self.send()
            }
        }
        func setSelected(_ id: String?) {}
        func discard() {}
    }

    let engine = OrderEngine()
    let devices = MacDevices()
    let store: SettingsStore
    let text = UIStrings()
    let appModel = AppModel()
    let freshInstall = false
    let masterMemoryAtLaunch: MasterMemory
    let localOnAtLaunch: Set<String>
    private(set) lazy var deviceVolumes = makeDeviceVolumes()
    private(set) lazy var systemMaster = makeSystemMaster()
    var metSpeakers: MetSpeakers {
        didSet {
            if metSpeakers != oldValue, let keys = metSpeakers.keys { store.save(ids: keys, forKey: Keys.metSpeakers) }
        }
    }
    var localVolumeMemory: LocalVolumeMemory
    var nativeAirPlay: NativeAirPlay? = NativeAirPlay()
    var nativeStarts = NativeSenderStarts()
    var castSender: CastSender? = CastSender()
    var castModel = CastModel() {
        didSet { store.save(cast: castModel, was: oldValue) }
    }
    var enabledAirPlay: Set<String> {
        didSet { if enabledAirPlay != oldValue { store.save(ids: enabledAirPlay, forKey: Keys.enabledAirPlay) } }
    }
    var enabledLocal: Set<String> {
        didSet {
            guard enabledLocal != oldValue else { return }
            store.save(ids: enabledLocal, forKey: Keys.enabledLocal)
            briefLoss.followSwitches(from: oldValue, to: enabledLocal)
        }
    }
    var masterVolume: Double {
        didSet {
            guard masterVolume != oldValue else { return }
            saveMasterForOlderVersions()
        }
    }
    var savedMaster: Double?
    var masterTrail = MasterVolumeTrail()
    var localVolume: [String: Double] {
        didSet { if localVolume != oldValue { store.save(levels: localVolume, forKey: Keys.localVolumes) } }
    }
    var localOffsetMs: [String: Double] = [:]
    var airplayVolume: [String: Double] {
        didSet { if airplayVolume != oldValue { store.save(levels: airplayVolume, forKey: Keys.airplayVolumes) } }
    }
    var airplayHeldLevel: [String: Double] = [:]
    var airPlayVolumeLog = RemoteVolumeLog()
    var groups: [SpeakerGroup] = []
    var zones: [SpeakerZone] {
        didSet {
            guard zones != oldValue else { return }
            store.save(zones: zones)
            if !SpeakerZone.differInNamesOnly(zones, oldValue) {
                forgetAirPlayHeldLevels(zonedFrom: oldValue)
                applyZoneVolumes()
            }
        }
    }
    var presets: [SpeakerPreset] {
        didSet { if presets != oldValue { store.save(presets: presets) } }
    }
    var presetFolds = PresetFolds()
    var chosenPreset: String?
    var pickedPreset: String?
    var autoConnect: Set<String> = []
    var speakerNames: SpeakerNames
    var hiddenSpeakers: HiddenSpeakers
    var showVirtualDevices = false
    var volumeKeys = true
    var volumeKeyTap: VolumeKeyTap?
    var volumeKeyTapRefused = false
    let levelPopup = LevelPopup()
    var airplayOrder: [String] = []
    var everyTimeGuard = EveryTimeGuard()
    var midRebuild = false
    var startHadSpeaker = false
    var localOrder: [String] = []
    var localListRead = false
    var localDevices: [String: AudioDevices.Device] = [:]
    var listedThisSession = AudioDevices.ListedThisSession()
    var localListed: [String] = []
    var localReference: String?
    var localHoldBacks: [String: Double] = [:]
    var localBoundDevices: [String: AudioObjectID] = [:]
    let freshLinks = FreshLinkWatch()
    let briefLoss = LocalBriefLoss()
    var stallRetry = OutputStallRetry()
    var runawayRetry = OutputRunawayRetry()
    var refusalRetry = OutputRefusalRetry()
    var startWait = OutputStartWait()
    var goneNotices = OutputGoneNotices()
    var calibrationRun: Calibration?
    var calibrateAllRun: Calibration?
    var equalizerModel: EqualizerSettings? = EqualizerSettings()
    var sessionHadSpeaker = false
    var ownOutput = OwnOutput()
    var captureInterrupted = false
    var session = 0
    var deviceRescanPending = false

    /// As AppDelegate.swift's init, 396 to 451.
    init(_ store: SettingsStore) {
        self.store = store
        store.keepOldPresets()
        let stored = store.load()
        let saved = stored.afterOlderVersion.atLaunch(holdingSpeakersOff: false)
        enabledAirPlay = saved.enabledAirPlay
        enabledLocal = saved.enabledLocal
        hiddenSpeakers = saved.hiddenSpeakers
        localOnAtLaunch = saved.enabledLocal
        masterMemoryAtLaunch = saved.masterMemory ?? MasterMemory(fresh: false)
        let metBefore = store.metSpeakers
        metSpeakers = MetSpeakers(stored: metBefore, fresh: false)
        masterVolume = saved.master
        localVolume = saved.localVolumes
        airplayVolume = saved.airplayVolumes
        zones = saved.zones
        presets = saved.foldedPresets
        speakerNames = saved.speakerNames
        localVolumeMemory = LocalVolumeMemory(remembered: saved.systemVolumesRemembered, found: saved.systemVolumesFound,
                                              left: saved.systemVolumesLeft)
        super.init()
        appModel.restoreMasterUnmute(saved.masterUnmute)
        if presets != saved.presets { store.save(presets: presets) }
        if masterVolume != stored.master { store.save(master: masterVolume) }
        if masterVolume != stored.masterLeft { store.save(masterLeft: masterVolume) }
        if metBefore == nil, let keys = metSpeakers.keys { store.save(ids: keys, forKey: Keys.metSpeakers) }
        _ = castModel.setZones(SpeakerZone.volumes(zones, kind: .cast))
        castModel.savedOn = saved.castOnAtLaunch
    }

    /// As applicationDidFinishLaunching, 485 to 519, and the engine's callbacks, 546 to 573.
    func launch() {
        appModel.actions.setMaster = { [weak self] in self?.setMasterVolume($0, by: $1) }
        appModel.actions.saveMasterUnmute = { [weak self] in self?.store.save(masterUnmute: $0) }
        engine.onOutputGone = { [weak self] uid, loss in
            guard let self else { return }
            self.goneNotices.lost(uid, loss)
            self.noteRelinked(uid)
            self.devicesChanged()
            self.checkBriefLosses()
        }
        engine.onOutputStarted = { [weak self] in self?.outputsStarted() }
        engine.onSourceSilenced = { [weak self] in self?.systemMaster.silences(true) }
        nativeAirPlay?.setZones(nativeZoneVolumes(zones))
        nativeAirPlay?.setMaster(masterVolume)
        castSender?.setMaster(masterVolume)
        systemMaster.follow(defaultOutput())
        recoverLocalVolumes()
        reconcileLocal()
        for id in Walk.airPlay {
            mac.clock.after(walk.draws("\(id) found", 0.1, 1)) { [weak self] in
                self?.receiver(.appeared(NativeReceiver(id: id, name: id, model: "", availability: .available, reason: nil, hints: [])))
            }
        }
        mac.clock.after(walk.draws("the TV found", 0.1, 1)) { [weak self] in
            guard let self else { return }
            let found = CastDeviceChange.appeared(CastDevice(id: Walk.cast, name: "Den"), offsetMs: nil)
            if let outcome = self.castModel.apply(found) { self.castOutcome(outcome) }
            self.castFollow()
        }
    }

    func receiver(_ change: NativeReceiverChange) {
        nativeAirPlay?.model.apply(change)
        refreshNativeRows()
    }
    func speakerState(_ id: String, _ state: NativeSpeakerEvent.State) {
        let event = NativeSpeakerEvent.state(id: id, state, retryMs: state == .retrying ? 2000 : nil)
        if nativeAirPlay?.model.apply(event) != nil { refreshNativeRows() } else { pushModel() }
    }
    /// As +NativeAirPlay's, without the codes no speaker here asks for.
    func refreshNativeRows() {
        guard let native = nativeAirPlay else { return }
        _ = adoptNativeRows(native.model, stopped: false)
        syncNativeSpeakers()
        pushModel()
    }

    /// As +Engine's startEngine and startFinished, 15 to 153, for a source that needs no permission.
    func startEngine(origin: StartOrigin) {
        guard !engine.isStarting, !engine.isRunning else { return }
        let hasSpeaker = StreamingPolicy.hasSpeaker(enabledAirPlay: playableAirPlay.union(castSwitchedOn), enabledLocal: enabledLocal)
        guard StreamingPolicy.starts(hasSpeaker: hasSpeaker, continuing: false, hadSpeaker: sessionHadSpeaker, origin: origin) else { return }
        ownOutput.started(hasSpeaker: hasSpeaker)
        engine.silencesSource = ownOutput.silent
        briefLoss.restart()
        _ = refusalRetry.reset()
        stallRetry.reset()
        runawayRetry.reset()
        startHadSpeaker = hasSpeaker
        engine.start({ [weak self] in
            guard let self else { return }
            self.midRebuild = false
            self.everyTimeGuard.streamStarted()
            self.sessionHadSpeaker = hasSpeaker
            self.session += 1
            self.systemMaster.start(self.defaultOutput(), silenced: self.ownOutput.silent)
            self.applyAirPlaySelection()
            self.syncCast()
            self.syncLocalOutputs(origin: origin)
            self.refreshStreamingViews()
        }, failed: { [weak self] in
            self?.stopEngine(.startFailed)
            self?.refreshStreamingViews()
        })
        refreshStreamingViews()
    }

    /// As +Windows' pushModel, 639 to 718, the levels in it.
    func pushModel() {
        noteSessionSpeaker()
        followOwnOutput()
        if appModel.masterOutput != systemMaster.systemOutputUID { appModel.masterOutput = systemMaster.systemOutputUID }
        if appModel.master != systemMaster.shown { appModel.master = systemMaster.shown }
        appModel.masterSilence = systemMaster.silence
        _ = followVolumeKeys()
        for side in walk.sides { side.follow(self) }
        _ = followDeviceVolumes()
    }

    /// As performQuitSteps, 867 to 905.
    func quit() {
        castSender = nil
        stopEngine(.quitting)
        engine.finishStopping()
        putBackLocalVolumes(localVolumeMemory.playing)
        deviceVolumes.stopFollowing()
    }

    /// As +DeviceVolume's.
    func makeDeviceVolumes() -> DeviceVolumes {
        let volumes = DeviceVolumes(access: HeardVolumes(), schedule: { mac.clock.after(0, $0) }, log: { _ in })
        volumes.onLevel = { [weak self] uid, level in
            guard let self else { return }
            let before = self.localVolumeMemory
            self.localVolumeMemory.reported(uid, level: level)
            if self.localVolumeMemory != before { self.saveLocalVolumes() }
        }
        return volumes
    }

    /// As +Presets' presetScene and savePreset, which read the rows of the window's list.
    func savePreset(_ id: String) {
        let on = speakersOnNow().filter { $0.facts.listed }.map { member -> PresetScene.Speaker in
            let volume: Double?
            switch member.kind {
            case .local: volume = localVolume[member.appID] ?? AppSettings.defaultVolume
            case .airplay: volume = airplayVolume[member.appID] ?? AppSettings.defaultVolume
            case .cast: volume = CastID.device(member.appID).flatMap { castModel.knownVolume(of: $0) }
            }
            return PresetScene.Speaker(key: member.key, volume: volume)
        }
        let scene = PresetScene(on: on, zones: zones, master: masterVolume, gains: Equalizer.Settings().gains,
                                masterModel: systemMaster.model, masterForOlder: systemMaster.forOlderVersions)
        guard let saved = PresetEdit.saving(id, scene: scene, id: id, to: presets, numbered: { "Preset \($0)" }) else { return }
        presets = saved
        chosenPreset = id
        pushModel()
    }

    func adoptNativeRows(_ model: NativeAirPlayModel, stopped: Bool) -> NativeRowsAdoption {
        let adoption = model.adopt(enabled: enabledAirPlay, known: airplayOrder, stopped: stopped, everyTime: &everyTimeGuard)
        airplayOrder = adoption.rows
        return adoption
    }
    func noteLocalDeviceList(_ devices: [AudioDevices.Device]) {
        if engine.isRunning { for side in walk.sides { side.follow(self, listing: devices) } }
        localListed = devices.map(\.uid)
        freshLinks.noteListing(localListed, now: mac.clock.now, session: engine.isRunning ? session : nil)
        localReference = "built-in"
        briefLoss.noteListing(localListed, enabled: enabledLocal, reference: localReference, now: mac.clock.now)
    }
    func noteRelinked(_ uid: String) { freshLinks.relinked(uid: uid, now: mac.clock.now) }
    var streamingShown: Bool { CaptureOpen.switchOn(running: engine.isRunning, starting: engine.isStarting) }
    /// L with a speaker on AirPlay (S177).
    var networkWaitMs: Double? { enabledAirPlay.isEmpty ? nil : 2250 }
    func AXIsProcessTrusted() -> Bool { true }
    @objc func logMasterGains() {}
    func postMasterNotice(_ notice: MasterNotice) {}
    func migrateLocalDelays(listed: [AudioDevices.Device]) {}
    func seedBluetoothOffsets(listed: [AudioDevices.Device]) {}
    func autoConnect(_ keys: [String]) {}
    func clearNotices(_ subjects: some Sequence<String>) { appModel.notices.clear(subjects) }
    func postNotice(_ message: String, subject: String, shortName: String? = nil) {
        appModel.notices.post(message, subject: subject, shortName: shortName)
    }
    func showAlert(_ message: String, style: NSAlert.Style) {}
    func shownName(airPlay id: String) -> String { id }
    func shownName(local uid: String, system: String) -> String { system }
    func memberName(_ member: ZoneMemberState) -> String { member.appID }
    func postPairFirst(_ keys: [String]) {}
    func showPresetNotice(_ preset: SpeakerPreset, leftOff: [PresetNotice.LeftOff], nothingChanged: Bool) {}
    func retimeLocalOutputs() {}
    func localHoldBackTargets() -> [String: Double] { [:] }
    func checkBriefLosses() {}
    func checkStartWaits() {}
    /// As the app's.
    func scheduleStallRetry(atS: Double) {
        mac.clock.after(max(atS - mac.clock.now, 0) + 0.1) { [weak self] in self?.syncLocalOutputs(origin: .automatic) }
    }
    func outputRefused(_ uid: String, _ refusal: String, busy: Bool, nowS: Double) {
        scheduleStallRetry(atS: refusalRetry.refused(uid, nowS: nowS, busy: busy).retryAtS)
    }
    func noteFreshLinkStart(_ uid: String, _ device: AudioDevices.Device) {}
    func pushSources() {}
    func endNativePinSessions(_ cause: StreamEnd, streaming: Bool, midRebuild: Bool) {}
    func turnOffNativeSpeaker(_ id: String, reason: NativeTurnOff, origin: StartOrigin) {
        walk.red("test", "an AirPlay speaker went off by itself", "\(id) \(reason)")
    }
    func turnOffAppearedAsking(_ asking: [NativeAirPlayPlan.TurnOff]) {}
    func nativeLabel(_ receiver: String) -> String { receiver }
    func refusedAsTargetMember(_ id: String, origin: StartOrigin) -> Bool { false }
    func refusedByHomeTheater(_ id: String, origin: StartOrigin) -> Bool { false }
    func refusedAsCantPlay(_ id: String, origin: StartOrigin) -> Bool { false }
    func endNativeAttempt(_ id: String) {}
    func beginNativeAttempts(_ ids: [String]) {}
    func nativeSwitchedOff(_ id: String) {}
    func castName(_ id: String) -> String { id }
    func shownCastName(_ id: String, listedAs listed: String) -> String { listed }
    func castLabel(_ id: String) -> String { id }
    func castLogLine(_ event: CastEvent) -> String? { nil }
}

var app: AppDelegate?

// MARK: What the user does

struct Step: CustomStringConvertible {
    enum Act: String {
        case start, stop, quit, kill, launch
        case master, mute, keyUp, keyDown, keyMute
        case row, zone, join, leave, delete
        case macVolume, macMute
        /// The System slider of an output's row in AudioSync.
        case slider
        case on, off, unplug, plug, plugElsewhere, defaultOutput, jack
        /// The USB speaker back in its first port.
        case plugBack
        /// The same back in the last other port it was in.
        case plugAgain
        case networkAway, networkBack
        case savePreset, preset
        /// A sleep and the wake, no timer passing in between; for pick 2 the USB speaker lost its power meanwhile and is back at once.
        case wake
        /// `AppDelegate.restart`, `value` s later, after `pick` refused tries.
        case restart
        /// `AppDelegate.captureLost`.
        case captureLost
    }
    var act: Act
    var pick: Int
    var value: Double
    var gap: Double
    var seed: UInt64
    var description: String { "\(act.rawValue)(\(pick), \(String(format: "%.3f", value))), then \(String(format: "%.2f", gap)) s" }
}

struct Order {
    var seed: UInt64
    var steps: [Step]
    /// An output comes back at another volume than it left with, half of the time one it had before; the recorded orders at the same.
    var othersTurnIt = false
    static let weights: [(act: Step.Act, weight: Int)] = [
        (.start, 9), (.stop, 7), (.quit, 2), (.kill, 2), (.launch, 2), (.master, 6), (.mute, 4), (.keyUp, 4), (.keyDown, 4),
        (.keyMute, 3), (.row, 8), (.zone, 4), (.join, 4), (.leave, 3), (.delete, 1), (.macVolume, 8), (.macMute, 2), (.on, 12),
        (.off, 7), (.unplug, 4), (.plug, 4), (.plugElsewhere, 3), (.defaultOutput, 5), (.jack, 3), (.networkAway, 2),
        (.networkBack, 2), (.savePreset, 3), (.preset, 5),
    ]
    /// The Bluetooth speaker unplugged right after Stop and back later, which random orders reach about once in 3,000.
    static func unpluggedAfterStop(_ seed: UInt64) -> Order {
        var order = Order(seed: seed), dice = Dice(seed)
        let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
            (.on, 3, 0, 3.5), (.macVolume, 2, dice.unit(), 0.05), (.stop, 0, 0, dice.between(0, 0.25)), (.unplug, 0, 0, 1.4),
            (.plug, 0, 1, 7),
        ]
        order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        return order
    }
    /// The Bluetooth speaker unplugged while it plays, then a quit or a kill, and a volume set in macOS after a launch without it.
    static func unpluggedAndQuit(_ seed: UInt64) -> Order {
        var order = Order(seed: seed), dice = Dice(seed)
        let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
            (.macVolume, 2, 0.895, 1), (.on, 3, 0, 3.5), (.macVolume, 2, 0.5, 1.5), (.unplug, 0, 0, 2), (seed / 5 % 2 == 0 ? .quit : .kill, 0, 0, 1),
            (.launch, 0, 0, 2), (.plug, 0, 1, 3.5), (.macVolume, 2, 0.2, 1.5), (.start, 0, 0, 3.5), (.stop, 0, 0, 4),
        ]
        order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        return order
    }
    /// The Mac's volume set while the Mac plays on, then a volume key right after Stop.
    static func keyAfterStop(_ seed: UInt64) -> Order {
        var order = Order(seed: seed), dice = Dice(seed)
        let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
            (.macVolume, 0, 0.3, 1), (.start, 0, 0, 1), (.on, 0, 0, 0), (.macVolume, 0, 0.6, 3.5), (.stop, 0, 0, dice.between(0.01, 0.5)),
            (.keyDown, 0, 0, 4),
        ]
        order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        return order
    }
    /// The USB speaker turned down after Stop, then plugged into another port, which has the same volume or one of its own.
    static func anotherPortAfterStop(_ seed: UInt64) -> Order {
        var order = Order(seed: seed), dice = Dice(seed)
        let port: (pick: Int, value: Double) = [(1, 0), (0, 0.05), (0, 0.8)][Int(seed / 5 % 3)]
        let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
            (.macVolume, 1, 0.1, 1), (.on, 2, 0, 3.5), (.stop, 0, 0, 4), (.macVolume, 1, 0, 1), (.plugElsewhere, port.pick, port.value, 1),
            (.start, 0, 0, 4), (.stop, 0, 0, 4),
        ]
        order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        return order
    }
    /// The Mac's own row switched on while the Mac plays on, with a louder volume remembered for it.
    static func ownRowWhilePlayingOn(_ seed: UInt64) -> Order {
        var order = Order(seed: seed), dice = Dice(seed)
        let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
            (.on, 0, 0, 3.5), (.macVolume, 0, 0.99, 0.5), (.stop, 0, 0, 3), (.off, 0, 0, 3), (.start, 0, 0, 3), (.on, 0, 0, 3),
        ]
        order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        return order
    }
    init(seed: UInt64) {
        self.seed = seed
        steps = []
        var dice = Dice(seed)
        let total = Order.weights.reduce(0) { $0 + $1.weight }
        for _ in 0..<40 {
            var at = dice.below(total)
            var act = Step.Act.start
            for entry in Order.weights {
                act = entry.act
                at -= entry.weight
                if at < 0 { break }
            }
            let gap: Double
            switch dice.below(8) {
            case 0: gap = 0
            case 1, 2: gap = dice.between(0.005, 0.12)
            case 3, 4: gap = dice.between(0.2, 0.8)
            case 5: gap = dice.between(0.9, 2.5)
            default: gap = dice.between(3, 7)
            }
            steps.append(Step(act: act, pick: dice.below(1000), value: dice.unit(), gap: gap, seed: dice.next()))
        }
    }
}

// MARK: What each speaker should play, by plain arithmetic

/// What unmuting returns to (S71, S429, S489).
struct Unmute {
    var heard = 50.0
    var mutedFrom: Double?
    var to: Double { mutedFrom ?? heard }
    mutating func moved(_ level: Double) {
        if level.rounded() != 0 { mutedFrom = nil }
        if level >= 5 { heard = level }
    }
    mutating func muting(_ level: Double) {
        moved(level)
        if level.rounded() != 0 { mutedFrom = level }
    }
}

struct Port {
    init(idle: Double) { (self.idle, last) = (idle, idle) }
    /// What the user last set, or was found, while AudioSync didn't play there.
    var idle: Double
    /// The same while it did.
    var play: Double?
    var leftAt: Double?
    /// The volumes the user set there, and whether AudioSync played there or faded out then.
    var set: [(at: Double, level: Double, held: Bool, fading: Bool)] = []
    /// It was unplugged at any moment, or came with the speaker from another port.
    var wentAway = false
    /// When it was last unplugged.
    var goneAt = 0.0
    var held = false
    /// A kill, or a quit while it was unplugged, left it at the level it played at.
    var owed = false
    /// The level the user set last, or it was found at first.
    var last: Double
    /// The level it came back at since then.
    var came: Double?
    var session = 0
    /// Unplugged while AudioSync played there: back in the same session is no new start.
    var away = false
}

struct KeptZone {
    let id: String
    var members: [String]
    var volume: Double
}

struct KeptPreset {
    struct Member {
        var key: String
        var own: Double?
        /// The same in 0.9.4, where a zone edit left it alone.
        var before: Double?
    }
    let id: String
    var members: [Member]
    var zones: [String: Double]
    var master: Double
}

/// What a copy of 0.9.4 does beside 0.9.4's own: the model AudioSync is held to, and wrong rules that must not pass for it.
enum Rule: String {
    case letsGo = "0.9.4's memory with one downward let-go added at the end of each fade, its own timers where they were and none of them while a start is under way"
    case waits = "0.9.4's own, its timed put-back left out while a start is under way"
    case equalToo = "a volume equal to the own one let go at the fade's end too"
    case dropped = "the own volume dropped at a Stop"
    case remembered = "what goes back at the fade's end also remembered"
    static let wrong = [Rule.equalToo, .dropped, .remembered]
}
/// What 0.9.4 stores for `uid`: the volume it last played at, the one before it played, and the one it was left at.
func stored(_ memory: Before.LocalVolumeMemory, _ uid: String) -> [Double?] { [memory.remembered[uid], memory.found[uid], memory.left[uid]] }

/// Version 0.9.4's volumes of the Mac's outputs, with the same rows and zones as set by the user, and S429's keys. Its functions and its
/// LocalVolumeMemory are tag v0.9.4's own text, which Tests/run-tests.sh puts into an extension of this class (`cut094`). By hand here is
/// what they call: the device list, the rows switched on and the engine are AudioSync's in this test, read when it reads its own.
class Before {
    /// Nil: 0.9.4 as it is.
    let rule: Rule?
    init(_ rule: Rule? = nil) { self.rule = rule }
    var level: [String: Double] = [:]
    var master = 100.0
    var unmute = Unmute()
    /// The rows by speaker key and the zones as the user's acts leave them there, where a zone edit leaves a row alone. AudioSync's are never read.
    var rows: [String: Double] = [:] {
        didSet {
            localVolume = [:]
            for (key, row) in rows where key.hasPrefix("lc:") { localVolume[String(key.dropFirst(3))] = row }
        }
    }
    var groups: [KeptZone] = [] {
        didSet { zones = groups.map { SpeakerZone(id: $0.id, name: $0.id, members: $0.members, volume: $0.volume) } }
    }
    /// The rows a zone edit has changed in AudioSync since.
    var edited: Set<String> = []
    /// The level a Cast session finds.
    var tv = 0.0
    private(set) var localVolume: [String: Double] = [:], zones: [SpeakerZone] = []
    var masterVolume: Double { master }
    let calibrationRun: AppDelegate.Calibration? = nil, calibrateAllRun: AppDelegate.Calibration? = nil
    func row(_ key: String) -> Double? { rows[key] ?? (key.hasPrefix("cc:") ? nil : AppSettings.defaultVolume) }
    func zone(of key: String) -> Double { groups.first { $0.members.contains(key) }?.volume ?? 100 }
    /// What a network speaker is sent.
    func networkLevel(_ key: String) -> Double { min(100, (row(key) ?? 0) * zone(of: key) / 100) }

    // MARK: What the tag's functions call

    typealias ProcessInfo = AppDelegate.ProcessInfo
    enum DispatchQueue {
        struct Queue {
            func asyncAfter(deadline: AppDelegate.VTime, execute run: @escaping () -> Void) {
                let side = Before.asks
                Before.queued = mac.clock.after(deadline.after) { side?.timerEnds(run) }
            }
        }
        static let main = Queue()
    }
    private static var queued: Int?
    private static weak var asks: Before?
    /// 0.9.4's put-backs while a start was under way, which AudioSync leaves out, each with the volume before and after it.
    private(set) var inAStart: [(port: String, start: Int, at: Double, was: Double, to: Double)] = []
    private func timerEnds(_ run: () -> Void) {
        guard engine.isStarting else { return run() }
        guard isPlain else { return }
        let playing = memory.playing, was = level
        run()
        for uid in playing.subtracting(memory.playing) {
            guard let port = mac.output(uid)?.port else { continue }
            inAStart.append((port: port, start: walk.startsBegun, at: mac.clock.now, was: was[port] ?? -1, to: level[port] ?? -1))
        }
    }
    final class Store {
        var levels: [String: [String: Double]] = [:]
        func save(levels new: [String: Double], forKey key: String) { levels[key] = new }
    }
    private static let idle = OrderEngine()
    fileprivate(set) weak var app: AppDelegate?
    var localOrder: [String] { app?.localOrder ?? [] }
    var localDevices: [String: AudioDevices.Device] { app?.localDevices ?? [:] }
    var enabledLocal: Set<String> { app?.enabledLocal ?? [] }
    var engine: OrderEngine { app?.engine ?? Before.idle }
    let devices = MacDevices()
    let store = Store()
    var localVolumeMemory = LocalVolumeMemory()
    private(set) lazy var deviceVolumes = makeDeviceVolumes()
    func attachableLocal(nowS: Double) -> Set<String> { app?.attachableLocal(nowS: nowS) ?? [] }

    /// This Mac's outputs at 0.9.4's own volumes; muting is the Mac's, and the user's or AudioSync's alone.
    final class Volumes: DeviceVolumeAccess {
        private unowned let side: Before
        private let volumes = MacVolumes()
        init(_ side: Before) { self.side = side }
        func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool { volumes.isSettable(device, control) }
        func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? {
            guard let value = volumes.read(device, control), control.part == .volume else { return volumes.read(device, control) }
            return mac.index(on: device).flatMap { side.level[mac.outputs[$0].port] } ?? value
        }
        func preferredStereoChannels(_ device: AudioDeviceID) -> [AudioObjectPropertyElement]? { nil }
        func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
            guard isSettable(device, control), let index = mac.index(on: device) else { return OSStatus(kAudioHardwareBadDeviceError) }
            guard control.part == .volume else { return OSStatus(kAudioHardwareNoError) }
            let output = mac.outputs[index], was = side.level[output.port]
            if walk.traced, side.isPlain {
                print(String(format: "      %8.3f s  0.9.4 writes \(output.uid) %.4f, by ", mac.clock.now - 1000, value) + Walk.callers())
            }
            side.level[output.port] = value
            if was != value { side.told(device) }
            return OSStatus(kAudioHardwareNoError)
        }
        func listen(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ changed: @escaping () -> Void) -> Bool {
            side.listeners[device, default: [:]][control] = changed
            return true
        }
        func stopListening(_ device: AudioDeviceID, _ control: DeviceVolumeControl) { side.listeners[device]?[control] = nil }
    }
    fileprivate var listeners: [AudioDeviceID: [DeviceVolumeControl: () -> Void]] = [:]
    /// As the tag's, for the master's row and the hints, which aren't here.
    private func makeDeviceVolumes() -> DeviceVolumes {
        let volumes = DeviceVolumes(access: Volumes(self), schedule: { mac.clock.after(0, $0) }, log: { _ in })
        volumes.onLevel = { [weak self] uid, level in
            guard let self else { return }
            let before = self.localVolumeMemory
            self.localVolumeMemory.reported(uid, level: level)
            if self.localVolumeMemory != before { self.keep() }
        }
        return volumes
    }
    private func keep() {
        store.save(levels: localVolumeMemory.remembered, forKey: AppSettings.Keys.systemVolumesRemembered)
        store.save(levels: localVolumeMemory.found, forKey: AppSettings.Keys.systemVolumesFound)
        store.save(levels: localVolumeMemory.left, forKey: AppSettings.Keys.systemVolumesLeft)
    }

    // MARK: Where the test calls it

    var isPlain: Bool { rule == nil }
    var memory: LocalVolumeMemory {
        get { localVolumeMemory }
        set {
            localVolumeMemory = newValue
            keep()
        }
    }
    /// macOS reports a change of that device's volume or mute.
    func told(_ device: AudioDeviceID) { listeners[device]?.values.forEach { $0() } }
    /// The user set a volume in macOS.
    func set(_ uid: String, _ new: Double) {
        guard let output = mac.output(uid), output.listed, output.hasVolume else { return }
        let changes = level[output.port] != new || output.muted && new > 0
        level[output.port] = new
        if changes { told(output.id) }
    }
    func slide(_ uid: String, _ level: Double) { setSystemVolume(uid, level) }
    /// A push of the model.
    func follow(_ app: AppDelegate) {
        self.app = app
        timed(localOrder.compactMap { localDevices[$0] }) { _ = followDeviceVolumes() }
    }
    /// A sync of the running engine's local outputs.
    func follow(_ app: AppDelegate, listing: [AudioDevices.Device]) {
        self.app = app
        timed(listing) { followLocalVolumes(listing: listing) }
    }
    func putBack(_ app: AppDelegate, _ uids: Set<String>) {
        self.app = app
        putBackLocalVolumes(uids)
    }
    func ended() {
        app = nil
        let saved = store.levels
        localVolumeMemory = LocalVolumeMemory(remembered: saved[AppSettings.Keys.systemVolumesRemembered] ?? [:],
                                              found: saved[AppSettings.Keys.systemVolumesFound] ?? [:],
                                              left: saved[AppSettings.Keys.systemVolumesLeft] ?? [:])
        deviceVolumes = makeDeviceVolumes()
        listeners = [:]
        timers = []
    }
    func relaunched() {
        recoverLocalVolumes()
        unmute = Unmute()
        if master != 100 { unmute.moved(master) }
    }
    func setMaster(_ level: Double) {
        let new = level.rounded() == 0 ? 0 : level
        if new != master { unmute.moved(new) }
        master = new
    }

    /// Its timed put-backs still to come, noted beside the tag's functions, which keep no list of them.
    fileprivate(set) var timers: [(number: Int, queued: Double, uids: Set<String>)] = []
    private func timed(_ listing: [AudioDevices.Device], _ run: () -> Void) {
        (Before.queued, Before.asks) = (nil, self)
        run()
        guard let number = Before.queued else { return }
        timers.removeAll { !mac.clock.isWaiting($0.number) }
        let plays = playsNow(listing)
        timers.append((number: number, queued: mac.clock.now, uids: localVolumeMemory.playing.filter { plays[$0] == nil && localDevices[$0] != nil }))
    }
    /// The first put-back of `uid` timed from `since` on.
    func timer(_ uid: String, since: Double) -> (number: Int, due: Double)? {
        timers.first { $0.queued >= since - 1e-9 && mac.clock.isWaiting($0.number) && $0.uids.contains(uid) }
            .map { (number: $0.number, due: $0.queued + LocalVolumeMemory.putBackAfterS) }
    }

    // MARK: What the rules add to it

    /// A Stop's fade ends: 0.9.4 does nothing then, `rule` puts back by 0.9.4's own routine what 0.9.4 holds a lower volume of its own
    /// for, by its own reading. Returns those outputs.
    @discardableResult
    func fadeEnds(_ app: AppDelegate) -> Set<String> {
        guard let rule, rule != .waits else { return [] }
        self.app = app
        let found = memory.found.filter { uid, own in
            guard memory.playing.contains(uid), localOrder.contains(uid), let device = localDevices[uid], let reads = deviceVolumes.level(device.id) else {
                return false
            }
            return rule == .equalToo ? own - reads < 0.001 : own - reads <= -0.001
        }
        putBackLocalVolumes(Set(found.keys))
        if rule == .remembered { for (uid, own) in found { memory.chosen(uid, level: own) } }
        return Set(found.keys)
    }
    func stopBegins() {
        guard rule == .dropped else { return }
        for uid in memory.playing { memory.refused(uid) }
    }
}

/// A settings file with every row, zone and preset chosen, and 0.9.4's levels from it.
struct Opening {
    /// The volumes by speaker key, as 0.9.4 keeps them: a network speaker's before its zone.
    var rows: [String: Double]
    var zones: [KeptZone]
    var presets: [KeptPreset]
    var master: Double
    func zone(of key: String) -> Double { zones.first { $0.members.contains(key) }?.volume ?? 100 }
    /// What a network speaker is sent.
    func level(of key: String) -> Double { min(100, (rows[key] ?? 0) * zone(of: key) / 100) }
    func loudness(_ key: String) -> Double {
        let row = key.hasPrefix("lc:") ? gain(rows[key] ?? 0) * gain(zone(of: key)) : gain(level(of: key))
        return 20 * log10(row * gain(master))
    }
    /// As 0.9.4 leaves it once `preset` is chosen.
    func choosing(_ preset: KeptPreset) -> Opening {
        var new = self
        new.master = preset.master
        for index in zones.indices { new.zones[index].volume = preset.zones[zones[index].id] ?? zones[index].volume }
        for member in preset.members { new.rows[member.key] = member.own }
        return new
    }
}

struct Red {
    let rule: String, cause: String
    var detail: String
    let step: Int
    var title: String { rule + ": " + cause }
    /// The output whose volume it is, and when.
    var port: String?
    var at = 0.0
}

func gain(_ position: Double) -> Double { pow(max(0, min(position, 100)) / 100, 3) }
func dB(_ ratio: Double) -> String { ratio.isFinite ? String(format: "%.1f dB over", 20 * log10(ratio)) : "where it should be silent" }

final class Walk {
    static let airPlay = ["kitchen", "hall"]
    static let cast = "den"
    static let speakers = ["built-in", "headphones", "usb", "bluetooth", "hdmi", "kitchen", "hall", "den"]
    /// How far a volume may be off, after a write and its reading.
    static let near = 0.0015

    let order: Order
    var values: [String: Any] = [:]
    var away: Set<String> = []
    var castLevel = 0.4
    /// The Cast speaker's level as its session started: its own one while its zone is at 0.
    var castFound = 0.4
    /// A session ended with a level the device hadn't answered.
    var castAskLost = false
    private var attempts: UInt64 = 0
    func nextAttempt() -> UInt64 {
        attempts += 1
        return attempts
    }

    var master = 100.0, published = 100.0
    var unmute = Unmute()
    /// Own volumes by speaker key.
    var own: [String: Double] = [:]
    var zones: [KeptZone] = []
    var presets: [KeptPreset] = []
    var ports: [String: Port] = [:]
    let before = Before(), waits = Before(.waits), model = Before(.letsGo), wrong = Rule.wrong.map { Before($0) }
    var sides: [Before] { [before, waits, model] + wrong }
    /// Why Master can differ from 0.9.4's.
    var masterWhy: String?
    /// How far the user is with these three, and how often all came: another default output picked, the last speaker off, one on again.
    private var towardsAgain = 0
    private(set) var onAgainAfterADefault = 0
    private func countsOnAgain(_ act: Step.Act, _ wasRunning: Bool) {
        let runs = app.map { $0.engine.isRunning || $0.engine.isStarting } ?? false
        switch act {
        case .defaultOutput: towardsAgain = 1
        case .off where wasRunning && !runs: towardsAgain = towardsAgain == 1 ? 2 : 0
        case .on where !wasRunning && runs:
            if towardsAgain == 2 { onAgainAfterADefault += 1 }
            towardsAgain = 0
        case .start, .stop, .quit, .kill, .restart: towardsAgain = min(towardsAgain, 1)
        default: break
        }
    }
    /// How often a speaker's gain was held against 0.9.4's, and with another one, by cause; and how often it was 0 as the Mac's own sound still played there.
    private(set) var gainLooks = 0, otherGains: [KnownGain: Int] = [:], gainsUnderTheMac = 0

    /// The USB speaker's UID now, and the one it had while the app hasn't taken the new one for it yet.
    var usb = "usb", usbBefore: String?
    /// The USB speaker has nothing saved, in settings that keep which speakers have played (S515).
    var usbUnsaved = false
    private var usbCount = 1
    private var step = 0
    private(set) var reds: [Red] = []
    private(set) var named: Set<String> = []
    /// What the user had changed there by `moment`; by the time alone, as a proof does it, the next act's change at that same time is among them.
    private func changes(_ port: String, by moment: Moment) -> [(at: Double, level: Double, held: Bool, fading: Bool)] {
        let all = ports[port]?.set ?? []
        return setsByTime ? all.filter { $0.at <= moment.at } : Array(all.prefix(moment.sets))
    }
    /// The user changed `port`'s volume after AudioSync let it go at a Stop's fade end and before 0.9.4 did, left it at the own one that let-go
    /// put back, and a Start after that brought back the volume played before the Stop, where it stands at `moment`.
    func changedBackBeforeAStart(_ port: String, by moment: Moment) -> Bool {
        let set = changes(port, by: moment)
        return (letGoes[port] ?? []).contains { one in
            guard let fade = fadesEnded[port]?.first(where: { $0.at == one.at }), let played = fade.reads,
                  let first = set.first(where: { $0.at >= one.at && $0.at < one.due && !$0.held }), let last = set.last, !last.held,
                  let start = startSteps.map({ stepAt[$0] }).filter({ $0 > first.at }).min() else { return false }
            return last.at < start && start <= moment.at && abs(last.level - fade.found) < 0.001 && abs(moment.now - played) <= Walk.near
        }
    }
    /// The user's last change of `port`'s volume came while a start was under way, after 0.9.4 had put its own one back in that start; AudioSync
    /// still held that own one, and it stands there at `moment`, once that session or start is over.
    func ownBackOverAStartsChange(_ port: String, by moment: Moment) -> Bool {
        guard moment.rests, let last = changes(port, by: moment).last else { return false }
        return before.inAStart.contains { one in
            one.port == port && abs(one.to - moment.now) <= Walk.near
                && (setInAStart[port] ?? []).contains { $0.start == one.start && $0.at >= one.at && $0.at == last.at }
        }
    }
    /// The user changed `port`'s volume after AudioSync let it go at a Stop's fade end and before 0.9.4 did. The next Start found exactly that
    /// level and held it as the own one; a Stop, Quit, kill or launch after it gave exactly that back over the user's last change, and it stands there.
    func ownByAChangeBeforeAStart(_ port: String, by moment: Moment) -> Bool {
        let set = changes(port, by: moment)
        guard moment.rests, let last = set.last else { return false }
        return (letGoes[port] ?? []).contains { one in
            guard let start = startSteps.map({ stepAt[$0] }).filter({ $0 > one.at }).min(), let own = set.last(where: { $0.at < start }),
                  !own.held, own.at >= one.at, own.at < one.due, abs(moment.now - own.level) <= Walk.near,
                  let found = founds[port]?.first(where: { $0.at >= start && $0.level != nil })?.level, abs(found - own.level) < 0.001 else { return false }
            return (writes[port] ?? []).contains { back in
                back.at >= last.at && back.at <= moment.at && abs(back.level - own.level) < 0.001
                    && order.steps.indices.contains { index in
                        stepAt.indices.contains(index) && Walk.ends.contains(order.steps[index].act) && stepAt[index] > start && stepAt[index] <= back.at
                    }
            }
        }
    }
    private static let ends: Set<Step.Act> = [.stop, .quit, .kill, .launch, .restart]
    /// The own volume AudioSync holds for each output whenever it changes, and every volume it wrote there; a proof changes them.
    var founds: [String: [(at: Double, level: Double?)]] = [:], writes: [String: [(at: Double, level: Double)]] = [:]
    private func noteFounds() {
        guard let memory = app?.localVolumeMemory else { return }
        for output in mac.outputs where output.hasVolume && memory.found[output.uid] != founds[output.port]?.last?.level {
            founds[output.port, default: []].append((at: mac.clock.now, level: memory.found[output.uid]))
        }
    }
    /// The own volume AudioSync still held for an output it played on as a Stop's fade ended, against what the output read, nil when it
    /// read none.
    struct FadeEnd {
        let at: Double, found: Double, reads: Double?
    }
    private(set) var fadesEnded: [String: [FadeEnd]] = [:]
    func stopBegins() -> (at: Double, step: Int) {
        for side in sides { side.stopBegins() }
        return (at: mac.clock.now, step: step)
    }
    /// The model's let-go of an output at the end, `at`, of the fade of the Stop at `stopStep`: 0.9.4's own first one timed since, `after` s
    /// after step `baseStep`, comes at `due`. In a replay it runs before the next act, `wait` s after that act's own time.
    struct LetGo {
        let uid: String, stopStep: Int, baseStep: Int, after: Double, at: Double, due: Double
        var wait = 0.0
    }
    private(set) var letGoes: [String: [LetGo]] = [:]
    /// For a replay: the let-goes to run once the gap of a step is over.
    var early: [Int: [LetGo]] = [:]
    private func runEarly(_ one: LetGo) {
        // Only the fade goes on: an output that answers or starts meanwhile would do it before an act it comes after in the order.
        if one.wait > 0, loose {
            mac.clock.pass(one.wait + 1e-6) { check() }
        } else if one.wait > 0 {
            mac.clock.holds(one.wait + 1e-6, but: app?.engine.fadeItem) { check() }
        }
        let timers = [before, waits].compactMap { $0.timer(one.uid, since: stepAt[one.baseStep] + one.after) }
        guard !timers.isEmpty else { return }
        for timer in timers { mac.clock.early(timer.number) }
        check()
    }
    func fadeEnds(_ stopped: (at: Double, step: Int)) {
        guard let app else { return }
        let memory = app.localVolumeMemory
        for (uid, found) in memory.found where memory.playing.contains(uid) {
            guard let output = mac.output(uid) else { continue }
            fadesEnded[output.port, default: []].append(FadeEnd(
                at: mac.clock.now, found: found, reads: output.listed && output.readable ? output.position : nil))
        }
        let goes = model.fadeEnds(app)
        for side in wrong { side.fadeEnds(app) }
        // A quit puts the rest back at once in 0.9.4 too.
        guard !acting else { return }
        for uid in goes {
            guard let port = mac.output(uid)?.port else { continue }
            let from = listings[port]?.last { $0.at > stopped.at } ?? (step: stopped.step, at: stopped.at)
            guard stepAt.indices.contains(from.step), let timer = before.timer(uid, since: from.at) else { continue }
            letGoes[port, default: []].append(LetGo(uid: uid, stopStep: stopped.step, baseStep: from.step, after: from.at - stepAt[from.step],
                                                    at: mac.clock.now, due: timer.due))
        }
    }
    /// The steps that brought an output back, and when.
    private(set) var listings: [String: [(step: Int, at: Double)]] = [:]
    /// For a scene in fixed times: how long a start takes to open and a Stop's fade to end.
    var pace: (start: Double, fade: Double)?
    /// What a replay with later acts takes over: how long each start took to open, what came back or into another port, at which volume, and
    /// everything the dice gave, by what it was for.
    struct Course {
        var starts: [Int: Double] = [:], returns: [Int: (level: Double?, refused: Bool)] = [:], arrivals: [Int: Double] = [:]
        var drawn: [String: [Double]] = [:]
    }
    /// What this walk chose, in turn: what for, at which step, and the value.
    struct Choice {
        let what: String, step: Int, value: Double
    }
    fileprivate(set) var choices: [Choice] = []
    /// For a replay that has to be red: a Stop's fade takes the dice's next number.
    var slips = false
    /// For a replay that has to be red: nothing waits while a fade goes on to its end.
    var loose = false
    /// The dice's number for `what`; in a replay the one the order had, which an act inside a fade would otherwise take from another step.
    func draws(_ what: String, _ low: Double, _ high: Double) -> Double { taken(what, mac.dice.between(low, high)) }
    private func taken(_ what: String, _ drawn: Double) -> Double {
        let number = course.drawn[what]?.count ?? 0, his = replays?.drawn[what] ?? []
        let value = his.indices.contains(number) ? his[number] : drawn
        course.drawn[what, default: []].append(value)
        noted(what, value)
        return value
    }
    private func noted(_ what: String, _ value: Double) { choices.append(Choice(what: what, step: step, value: value)) }
    /// `otherwise` left out a choice of the last step that only one of the two had.
    private(set) var dueAfterTheEnd = false
    /// The first choice of this replay that isn't the one of the `order` it plays again, each kind in turn. One within the last step may fall due
    /// after the end in the other.
    func otherwise(than order: Walk) -> (detail: String, step: Int)? {
        let his = Dictionary(grouping: order.choices, by: \.what), mine = Dictionary(grouping: choices, by: \.what)
        let last = self.order.steps.count - 1
        for what in Set(his.keys).union(mine.keys).sorted() {
            let first = his[what] ?? [], again = mine[what] ?? []
            let ends = [first, again].map { $0.filter { $0.step < last }.count }
            if ends[0] != ends[1] {
                let parted = zip(first, again).first { $0.step != $1.step }.map { min($0.step, $1.step) }
                let step = parted ?? (first.count > again.count ? first : again)[min(first.count, again.count)].step
                return (detail: "\(what): \(ends[0]) before the last step, \(ends[1]) as it is played again", step: step)
            }
            for (was, now) in zip(first, again) where was.value != now.value {
                let values = String(format: "%.4f at step %d, %.4f at step %d as it is played again", was.value, was.step, now.value, now.step)
                return (detail: "\(what): " + values, step: was.step)
            }
            if first.count != again.count { dueAfterTheEnd = true }
        }
        return nil
    }
    private var course = Course(), replays: Course?
    private(set) var startsBegun = 0
    /// The steps that began a start.
    private(set) var startSteps: Set<Int> = []
    func startBegins(drawn: Double) -> (number: Int, seconds: Double) {
        startsBegun += 1
        if acting { startSteps.insert(step) }
        let own = taken("a start", pace?.start ?? drawn), seconds = replays?.starts[startsBegun] ?? own
        tape("opens", seconds)
        return (number: startsBegun, seconds: seconds)
    }
    func fades(drawn: Double) -> Double {
        let late = slips ? mac.dice.between(0.02, 0.5) : nil
        slips = false
        let own = pace?.fade ?? drawn, seconds = late ?? taken("a Stop's fade", own)
        if late != nil { noted("a Stop's fade", seconds) }
        tape("fades", seconds)
        return seconds
    }

    /// This walk's acts as they come, for the program built inside v0.9.4 (Tests/orderstag.swift): one a line, at its time.
    private var taped: [String] = []
    var title: String?
    var untaped = false
    private func tape(_ act: String, _ fields: Any...) {
        guard tapeFile != nil else { return }
        var line = "\(act)\t\(mac.clock.now)"
        for field in fields { line += "\t\(field)" }
        taped.append(line)
    }
    private func tapeListed(_ uid: String) {
        guard let output = mac.output(uid) else { return }
        tape("listed", uid, output.id, output.name, output.transport, output.hasVolume, output.source, before.level[output.port] ?? output.position,
             output.muted, output.readable, output.refuses)
    }
    private static let tapes: Set<Step.Act> = [.start, .stop, .quit, .kill, .launch, .keyUp, .keyDown, .keyMute, .row, .macVolume, .macMute, .slider, .on,
                                               .off, .unplug, .plug, .plugElsewhere, .plugBack, .plugAgain, .defaultOutput, .master, .mute, .wake, .restart]
    /// Only an order whose acts the other program knows, and none played again with a let-go early.
    private func keepTape() {
        guard let tapeFile, !untaped, replays == nil, early.isEmpty, opening == nil, order.steps.allSatisfy({ Walk.tapes.contains($0.act) }) else { return }
        var name = title ?? "seed \(order.seed):"
        if title == nil { for step in order.steps { name += " \(step.act.rawValue)(\(step.pick), \(step.value))" } }
        let lines: [String] = ["scene\t" + name] + taped
        tapeFile.write(Data((lines.joined(separator: "\n") + "\n").utf8))
    }
    func startOpened(_ number: Int, after seconds: Double) { course.starts[number] = seconds }
    /// This order again on the same devices, with some of 0.9.4's let-goes early.
    func replay(_ early: [Int: [LetGo]]) -> Walk {
        let again = Walk(order)
        again.early = early
        (again.opening, again.usbUnsaved, again.meddles, again.replays) = (opening, usbUnsaved, meddles, course)
        again.pace = pace
        return again
    }
    /// Where a listed output's volume stands right after step `key / 2`'s act, or for an odd `key` as that step ends, and in 0.9.4;
    /// the volume the user set there last, and the one it came back at since; whether a Stop's fade is still going; and the wrong rules' volumes.
    struct Moment {
        let key: Int, now: Double, then: Double, his: Double, came: Double?, at: Double, fading: Bool, wrong: [Double]
        /// 0.9.4's volume as it is, and whether `then` is the one without its put-back in a start.
        let tag: Double, inAStart: Bool
        /// AudioSync doesn't play there, and no fade goes on there or after a Stop.
        let rests: Bool
        /// How many changes the user had made there: the next act's can come at the same time.
        let sets: Int
    }
    /// What an output is held to: 0.9.4's volume, or, where AudioSync stands apart from it since 0.9.4 put one back while a start was under
    /// way, exactly that of 0.9.4's own functions without that put-back.
    private func wanted(_ output: Mac.Output) -> (level: Double, inAStart: Bool) {
        let port = output.port, tag = before.level[port] ?? -1, without = waits.level[port] ?? -1
        let causes = before.inAStart.contains { $0.port == port }
        let isIt = causes && abs(output.position - tag) > Walk.near && abs(output.position - without) <= Walk.near
        return (level: isIt ? without : tag, inAStart: isIt)
    }
    private var killedAt = -Double.infinity
    /// The user's changes while a start was under way, by output.
    private var setInAStart: [String: [(start: Int, at: Double)]] = [:]
    /// Louder than 0.9.4 and the user's last level by a put-back left out in a start, and passed: where it already stood, or its own volume back
    /// at the launch after a kill or after the user changed it later in that start. Every one is printed.
    private(set) var passed: [String] = []
    private func louderInAStart(_ output: Mac.Output, tag: Double, his: Double) {
        let port = output.port, now = output.position, those = before.inAStart.filter { $0.port == port }
        let stood = those.contains { abs($0.was - now) <= Walk.near }
        let back = those.contains { abs($0.to - now) <= Walk.near && $0.at < killedAt }
        let line = String(format: "\(port) at %.4f, %.4f in 0.9.4, set to %.4f last, its own %.4f", now, tag, his, those.last?.to ?? -1)
        let changed = those.contains { one in
            abs(one.to - now) <= Walk.near && (setInAStart[port] ?? []).contains { $0.start == one.start && $0.at >= one.at }
        }
        guard stood || back || changed else {
            return red("D", "louder than in 0.9.4 and than the user's last level, by a put-back left out in a start", line)
        }
        let words = line + (stood ? ", where it already stood" : back ? ", back after a kill" : ", back after a change the user made during the start")
        if passed.last?.hasSuffix(words) != true { passed.append(String(format: "%.2f s, ", mac.clock.now - 1000) + words) }
    }
    /// The moments an output stands where it was, as 0.9.4 put its own volume back while a start was under way.
    var inAStart: [String: [Moment]] { moments.mapValues { $0.filter(\.inAStart) }.filter { !$0.value.isEmpty } }
    private(set) var moments: [String: [Moment]] = [:]
    private func rests(_ uid: String) -> Bool {
        guard let engine = app?.engine else { return true }
        return engine.stopping == nil && engine.renderers[uid] == nil && !engine.leaving.contains { $0.uid == uid }
    }
    private func note(_ key: Int) {
        for output in mac.outputs where output.hasVolume {
            let port = output.port
            if offModel[port] == nil, let off = unlikeModel(output, output.position, app.map { app -> [Double?] in
                let memory = app.localVolumeMemory
                return [memory.remembered[output.uid], memory.found[output.uid], memory.left[output.uid]]
            }) {
                let when = key % 2 == 0 ? "right after" : "at the end of"
                offModel[port] = Red(rule: "D", cause: "the Mac's volume is \(off.how) \(Rule.letsGo.rawValue)",
                                     detail: String(format: "%.2f s, \(when) step \(key / 2): \(port) ", mac.clock.now - 1000) + off.what,
                                     step: key / 2, port: port, at: mac.clock.now)
            }
            for (index, side) in wrong.enumerated() where unlikeModel(output, side.level[port] ?? -1, stored(side.memory, output.uid)) != nil {
                wrongOffModel.insert(index)
            }
            look(output, key)
            guard output.listed else { continue }
            let wants = wanted(output), tag = before.level[port] ?? -1, his = ports[port]?.last ?? -1
            if wants.inAStart, output.position > max(tag, his) + Walk.near { louderInAStart(output, tag: tag, his: his) }
            moments[port, default: []].append(Moment(
                key: key, now: output.position, then: wants.level, his: his, came: ports[port]?.came,
                at: mac.clock.now, fading: app?.engine.stopping != nil, wrong: wrong.map { $0.level[port] ?? -1 },
                tag: tag, inAStart: wants.inAStart, rests: rests(output.uid), sets: ports[port]?.set.count ?? 0))
        }
    }
    /// Each output's volume as each step ends, by the tag's functions and in AudioSync, and how many looks were taken.
    private(set) var bothWays: [String: [(tag: Double, ours: Double)]] = [:], looks = 0
    private func look(_ output: Mac.Output, _ key: Int) {
        looks += 1
        if key % 2 == 1 { bothWays[output.port, default: []].append((tag: before.level[output.port] ?? -1, ours: output.position)) }
    }
    func standsApart(_ port: String) -> String {
        var apart: [String] = []
        for (index, step) in (bothWays[port] ?? []).enumerated() where abs(step.ours - step.tag) > Walk.near {
            apart.append(String(format: "step %d ours %.2f, 0.9.4 %.2f", index + 1, step.ours, step.tag))
        }
        return apart.isEmpty ? "as v0.9.4's own functions after every step" : "still there, " + apart.joined(separator: "; ")
    }
    /// One line for an output 0.9.4 brings to the same half a second later: by the tag's functions and in AudioSync as the step it stands
    /// furthest apart in ends, for how long it is apart by the moments looked at, and where it ends against the last level the user set.
    func laterLine(_ port: String, _ apart: [Moment]) -> String {
        guard let most = apart.max(by: { abs($0.now - $0.then) < abs($1.now - $1.then) }), let all = moments[port], let end = all.last,
              let steps = bothWays[port], let last = steps.last else { return "" }
        var quieter = 0.0, louder = 0.0
        for (one, next) in zip(all, all.dropFirst()) {
            let by: Double = one.now - one.then, seconds: Double = next.at - one.at
            if by < -Walk.near { quieter += seconds } else if by > Walk.near { louder += seconds }
        }
        let index = steps.count - order.steps.count + most.key / 2, at = steps.indices.contains(index) ? steps[index] : last
        let worst = String(format: "step %d right then %.4f, %.4f in 0.9.4, as it ends %.2f|%.2f", most.key / 2, most.now, most.then, at.tag, at.ours)
        let long = String(format: "quieter %.2f s, louder %.2f s", quieter, louder)
        let ends = String(format: "ends %.2f|%.2f, set to %.4f last", last.tag, last.ours, end.his)
        let came: String = end.came.map { String(format: ", came back at %.4f since", $0) } ?? ""
        let above: String = end.now > end.his + Walk.near ? ", ENDS ABOVE HIS" : ""
        return "\(port): \(worst); \(long); \(ends)\(came)\(above)"
    }
    /// Where the output at `port` ends, in AudioSync and in 0.9.4.
    func endsAt(_ port: String) -> String {
        moments[port]?.last.map { String(format: "; ends at %.4f, %.4f in 0.9.4", $0.now, $0.tag) } ?? ""
    }
    /// One line for a scene: by the tag's functions and AudioSync's, as each step ends.
    func inBoth(_ port: String) -> String {
        "    \(port) by v0.9.4's own functions|in AudioSync: "
            + (bothWays[port] ?? []).map { String(format: "%.2f|%.2f", $0.tag, $0.ours) }.joined(separator: ", ")
    }

    /// Job 1: the first step an output's volume, or what is stored for it, isn't the model's, and the wrong rules that differ from it.
    private(set) var offModel: [String: Red] = [:], wrongOffModel: Set<Int> = []
    private func unlikeModel(_ output: Mac.Output, _ level: Double, _ kept: [Double?]?) -> (how: String, what: String)? {
        let wanted = model.level[output.port] ?? -1
        if output.listed, abs(level - wanted) > Walk.near {
            return (how: level > wanted ? "louder than by" : "quieter than by", what: String(format: "at %.4f, not %.4f", level, wanted))
        }
        func text(_ level: Double?) -> String { level.map { String(format: "%.4f", $0) } ?? "nothing" }
        guard let kept else { return nil }
        for (name, both) in zip(["last played", "before it played", "left"], zip(kept, stored(model.memory, output.uid))) {
            if both.0 == nil && both.1 == nil { continue }
            if let one = both.0, let other = both.1, abs(one - other) <= Walk.near { continue }
            return (how: "stored otherwise than by", what: "\(name) \(text(both.0)), not \(text(both.1))")
        }
        return nil
    }
    /// Job 2: the outputs that stand apart from 0.9.4 where it does the same with its own let-go run once before the next act, and those where only
    /// the let-go at the fade's end explains it, each with where; and the wrong rules red by this.
    var later: [String: [Moment]] = [:], onlyLetGo: [String: [Moment]] = [:], wrongHarm: Set<Int> = []
    var isApart: Bool { !later.isEmpty || !onlyLetGo.isEmpty }
    /// What isn't red though not as in 0.9.4, for a scene.
    var allowances: [String] {
        named.sorted() + later.keys.sorted().map { "\($0) as 0.9.4 does it half a second later" }
            + onlyLetGo.keys.sorted().map { "\($0) apart from 0.9.4 by the let-go alone" }
            + inAStart.keys.sorted().map { "\($0) where it was, as 0.9.4 put its own volume back while a start was under way" }
    }
    /// Where each output's volume stands, and in 0.9.4, as the Mac's own sound returns after a Stop.
    private(set) var asItReturns: [String: (now: Double, then: Double)] = [:]
    func ownSoundReturns() {
        for output in mac.outputs where output.hasVolume { asItReturns[output.port] = (now: output.position, then: before.level[output.port] ?? -1) }
    }
    /// The last two of them until then, in words.
    func fades(_ port: String, until: Double = .infinity) -> String {
        (fadesEnded[port] ?? []).filter { $0.at <= until }.suffix(2).map { fade -> String in
            let start = String(format: "; as the fade ended at %.2f s, found %.4f, ", fade.at - 1000, fade.found)
            guard let reads = fade.reads else { return start + "nothing read" }
            let side = abs(fade.found - reads) < 0.001 ? "equal to" : fade.found < reads ? "lower than" : "higher than"
            return start + side + String(format: " the %.4f read", reads)
        }.joined()
    }
    /// An output went away in this order.
    private(set) var goesAway = false
    /// The names of what is louder than in 0.9.4, each with the most it is over, as a ratio.
    private(set) var louder: [String: Double] = [:]
    /// Where an output plays louder than in 0.9.4 now, and where one did for a moment.
    private var jumps: [String: (since: Double, over: Double, level: Double, aboveHis: Bool, streaming: Bool, rested: Bool)] = [:]
    private(set) var brief: [(red: Red, over: Double, level: Double, aboveHis: Bool, streaming: Bool)] = []
    private var acting = false, sliding = false, stopsSeen = 0
    private var sessions = 0, wasRunning = false
    /// For a scene: when each step came, when the first speaker was heard and whether AudioSync streamed at the last key; from step `watched` on, how loud every
    /// output got, and the Mac's volume and Master right after that step and at the end.
    var watched: Int?
    private(set) var stepAt: [Double] = []
    private(set) var comesUpAt: Double?
    private(set) var streamedAtKey = false
    private(set) var loudest: [String: Double] = [:]
    private(set) var stood: [(volume: Double, master: Double)] = []
    /// For a scene: one output, and since each change on it how loud the Mac's own sound and AudioSync's play there, its
    /// volume, how loud 0.9.4 is there, and the volume it leaves.
    struct Heard: Equatable {
        var at = 0.0
        var mac = 0.0, ours = 0.0, volume = 0.0, in094 = 0.0, volume094 = 0.0
    }
    var watchedOutput: String?
    /// The watched output since each change of its volume, the user's last one there or AudioSync's copy: which copy, and whether it has started.
    struct Sounding: Equatable {
        var at = 0.0
        var number: Int?
        var started = false, level = 0.0, level094 = 0.0, his = 0.0
    }
    private(set) var sounding: [Sounding] = []
    private(set) var heard: [Heard] = []
    /// For a scene: the settings file it starts from, and a look after each step.
    var opening: Opening?
    var looked: ((Int) -> Void)?
    /// For a scene: what goes on with its devices after a step, in a replay too.
    var meddles: ((Walk, Int) -> Void)?

    init(_ order: Order) { self.order = order }

    // MARK: The arithmetic

    func ownOf(_ key: String) -> Double? { own[key] ?? (key.hasPrefix("cc:") ? nil : 60) }
    func zoneOf(_ key: String) -> Double { zones.first { $0.members.contains(key) }?.volume ?? 100 }
    func uid(_ speaker: String) -> String { speaker == "usb" ? usb : speaker }
    func key(_ speaker: String) -> String {
        if speaker == Walk.cast { return "cc:" + speaker }
        return Walk.airPlay.contains(speaker) ? "ap:native:" + speaker : "lc:" + uid(speaker)
    }
    func localGain(_ uid: String) -> Double { gain(ownOf("lc:" + uid) ?? 0) * gain(zoneOf("lc:" + uid)) * gain(master) }
    /// The own volume after a move from one zone to another that keeps what is heard (S518).
    static func kept(_ own: Double, from: Double, to: Double) -> Double {
        let heard = min(100, own * from / 100)
        return to == 0 ? heard : min(100, heard * 100 / to)
    }
    func setMaster(_ level: Double) {
        master = level.rounded() == 0 ? 0 : level
        if master != published {
            published = master
            unmute.moved(master)
        }
    }
    static func after(_ key: VolumeKeys.Key, _ level: Double, _ unmuteTo: Double) -> Double {
        switch key {
        case .up: return level.rounded() == 0 ? unmuteTo : min(100, level + 3)
        case .down: return max(0, level - 3)
        case .mute: return level.rounded() == 0 ? unmuteTo : 0
        }
    }
    func changeZones(_ edit: (inout [KeptZone]) -> Void) {
        let old = zones
        edit(&zones)
        edit(&before.groups)
        for key in Set(old.flatMap(\.members)).union(zones.flatMap(\.members)) {
            let from = old.first { $0.members.contains(key) }, to = zones.first { $0.members.contains(key) }
            guard from?.id != to?.id else { continue }
            if let volume = ownOf(key) {
                let kept = Walk.kept(volume, from: from?.volume ?? 100, to: to?.volume ?? 100)
                own[key] = kept
                if abs(kept - (before.row(key) ?? 0)) > 1e-9 { before.edited.insert(key) } else { before.edited.remove(key) }
            }
            for p in presets.indices {
                let left = from.flatMap { presets[p].zones[$0.id] }, joined = to.flatMap { presets[p].zones[$0.id] }
                guard left != nil || joined != nil else { continue }
                for m in presets[p].members.indices where presets[p].members[m].key == key {
                    presets[p].members[m].own = presets[p].members[m].own.map { Walk.kept($0, from: left ?? 100, to: joined ?? 100) }
                }
            }
        }
        for gone in Set(old.map(\.id)).subtracting(zones.map(\.id)) {
            for p in presets.indices { presets[p].zones[gone] = nil }
        }
    }

    // MARK: The Mac's outputs

    func rendering() -> Set<String> {
        guard let app, app.engine.isRunning else { return [] }
        return app.attachableLocal(nowS: mac.clock.now).filter { mac.output($0)?.listed == true }
    }
    /// Where the Mac's own sound plays now.
    var originalOn: Set<String> {
        guard app?.engine.originalPlays ?? true, let output = mac.listedDefault else { return [] }
        return Set([output.uid] + output.parts)
    }

    /// Takes the USB speaker's new UID once the app has (S384).
    private func followUSB() {
        guard let old = usbBefore, let app, app.localDevices[old] == nil else { return }
        usbBefore = nil
        let was = "lc:" + old, now = "lc:" + usb
        own[now] = own.removeValue(forKey: was)
        before.rows[now] = before.rows.removeValue(forKey: was)
        if before.edited.remove(was) != nil { before.edited.insert(now) }
        for z in zones.indices { zones[z].members = zones[z].members.map { $0 == was ? now : $0 } }
        for z in before.groups.indices { before.groups[z].members = before.groups[z].members.map { $0 == was ? now : $0 } }
        for p in presets.indices {
            for m in presets[p].members.indices where presets[p].members[m].key == was { presets[p].members[m].key = now }
        }
    }

    /// Which outputs AudioSync plays on by now, and what the user's last choice for each is then.
    func follow() {
        followUSB()
        let playing = rendering()
        if let app, app.engine.isRunning != wasRunning {
            wasRunning = app.engine.isRunning
            if wasRunning { sessions += 1 }
        }
        for output in mac.outputs where output.hasVolume {
            guard var port = ports[output.port] else { continue }
            let held = playing.contains(output.uid) && !originalOn.contains(output.uid)
            guard held != port.held else { continue }
            port.held = held
            if held {
                if port.play == nil || abs((port.leftAt ?? -1) - port.idle) > 0.001 { port.play = port.idle }
                port.owed = false
                (port.session, port.away) = (sessions, false)
            } else {
                port.leftAt = port.idle
            }
            ports[output.port] = port
        }
    }

    private func told(_ device: AudioDeviceID) {
        for side in sides { side.told(device) }
        mac.told(device)
    }
    func userSet(_ uid: String, _ level: Double, taped: Bool = true) { userSet(uid, level, taped: taped) { _ in level } }
    /// `then`: what the same act makes of 0.9.4's volume, nil when nothing.
    func userSet(_ uid: String, _ level: Double, taped: Bool = true, then: ((Double) -> Double)?) {
        answers(uid)
        guard let index = mac.index(of: uid), mac.outputs[index].listed, mac.outputs[index].hasVolume else { return }
        let output = mac.outputs[index]
        if abs(output.position - level) > 0.001, var port = ports[output.port] {
            if port.held { port.play = level } else { (port.idle, port.owed) = (level, false) }
            ports[output.port] = port
        }
        ports[output.port]?.last = level
        ports[output.port]?.came = nil
        if app?.engine.isStarting == true { setInAStart[output.port, default: []].append((start: startsBegun, at: mac.clock.now)) }
        let held = ports[output.port]?.held == true
        let fading = app?.engine.stopping != nil || app?.engine.leaving.contains { $0.uid == uid } == true
        ports[output.port]?.set.append((at: mac.clock.now, level: level, held: held, fading: fading))
        if let then, taped { tape("set", uid, then(before.level[output.port] ?? 0)) }
        if let then { for side in sides { side.set(uid, then(side.level[output.port] ?? 0)) } }
        mac.outputs[index].level[output.source] = level
        if level > 0 { mac.outputs[index].muted = false }
        let changes = output.position != level || output.muted && level > 0
        if traced { print(String(format: "      \(uid) set to %.4f, \(changes ? "reported" : "where it stands: not reported")", level)) }
        if changes { mac.told(output.id) }
    }

    // MARK: Checks

    func red(_ rule: String, _ cause: String, _ detail: @autoclosure () -> String) {
        let title = rule + ": " + cause
        guard !reds.contains(where: { $0.title == title }) else { return }
        reds.append(Red(rule: rule, cause: cause, detail: String(format: "%.2f s: ", mac.clock.now - 1000) + detail(), step: step, at: mac.clock.now))
    }
    /// `over`: how much louder than in 0.9.4 that is.
    func count(_ name: String, over: Double = 1) {
        named.insert(name)
        if over > 1.01 { louder[name] = max(over, louder[name] ?? 0) }
    }

    /// How loud 0.9.4 would play there now.
    func loudnessBefore(_ uid: String) -> Double {
        guard let output = mac.output(uid), output.listed, !output.muted else { return 0 }
        let device = output.hasVolume ? Mac.loudness(at: before.level[output.port] ?? 0) : 1
        let isDefault = uid == mac.defaultUID || mac.listedDefault?.parts.contains(uid) == true
        let original = isDefault && !(app?.engine.tapOpen ?? false) ? device : 0
        guard app?.engine.renderers[uid] != nil || app?.engine.leaving.contains(where: { $0.uid == uid }) == true else { return original }
        return max(original, device * before.gainNow(uid))
    }
    /// The gain or network level x Master a speaker gets now, against the one from 0.9.4's own rows, zones and Master.
    private func gainAsBefore(_ key: String, _ ours: Double, _ then: Double) {
        gainLooks += 1
        // checkApp holds the levels to 0.01 of 100.
        guard abs(ours - then) > 1e-6 + (key.hasPrefix("lc:") ? 0 : 0.01 * then + 1e-5) else { return }
        let row = abs((ownOf(key) ?? 0) - (before.row(key) ?? 0)) > 1e-9, level = abs(before.master - master) > 1e-5
        let named = (!row || before.edited.contains(key) && knownGains.contains(.zoneEdit)) && (!level || masterWhy != nil && knownGains.contains(.unmute))
        guard row || level, named else { return red("A", gainNot094s, String(format: "\(key) at %.6f, %.6f in 0.9.4", ours, then)) }
        if row { otherGains[.zoneEdit, default: 0] += 1 }
        if level { otherGains[.unmute, default: 0] += 1 }
    }
    /// The app wrote a volume.
    private func wrote(_ uid: String, _ level: Double) {
        // The user's own, already counted.
        if sliding { return }
        if let port = mac.output(uid)?.port { writes[port, default: []].append((at: mac.clock.now, level: level)) }
        if traced { print(String(format: "      %8.3f s  AudioSync writes \(uid) %.4f, by ", mac.clock.now - 1000, level) + Walk.callers()) }
        follow()
    }

    private func check() {
        follow()
        noteFounds()
        if let app { checkApp(app) }
        louderNow()
        watch()
        if traced { trace() }
    }

    /// Rule E: an output that ends every step as in 0.9.4 isn't louder in between, from a Stop to the next Start; while AudioSync
    /// plays that is counted, and red above the user's last level too.
    private func louderNow() {
        for output in mac.outputs where output.hasVolume {
            let port = output.port, fading = app?.engine.leaving.contains { $0.uid == output.uid && $0.gain > 0 } == true
            let heard = fading || originalOn.contains(output.uid) || app?.engine.renderers[output.uid] != nil
            let over = Mac.loudness(at: output.position) / max(Mac.loudness(at: max(0, wanted(output).level)), 1e-9)
            if output.listed, !output.muted, heard, over > 1.01, output.position > 0 {
                let jump = jumps[port]
                jumps[port] = (since: jump?.since ?? mac.clock.now, over: max(over, jump?.over ?? 0), level: jump?.level ?? output.position,
                               aboveHis: jump?.aboveHis == true || output.position > (ports[port]?.last ?? 1) + Walk.near,
                               streaming: jump?.streaming ?? wasRunning, rested: jump?.rested ?? false)
            } else {
                landed(port)
            }
        }
    }
    /// It is as loud as 0.9.4 again.
    private func landed(_ port: String) {
        guard let jump = jumps.removeValue(forKey: port), !jump.rested, mac.clock.now > jump.since else { return }
        let red = Red(rule: "E", cause: jump.streaming ? louderWhilePlaying : "louder than in 0.9.4 for a moment between a Stop and the next Start",
                      detail: String(format: "%.2f s: \(port) at %.2f, \(dB(jump.over)) for %.3f s, set to %.4f last", jump.since - 1000, jump.level,
                                     mac.clock.now - jump.since, ports[port]?.last ?? -1),
                      step: step, port: port, at: jump.since)
        brief.append((red: red, over: jump.over, level: jump.level, aboveHis: jump.aboveHis, streaming: jump.streaming))
    }

    /// The app's functions, or those of 0.9.4's side, on the way to this call, the nearest first.
    static func callers() -> String {
        let names = ["putBackLocalVolumes", "followLocalVolumes", "recoverLocalVolumes", "setSystemVolume", "defaultOutputChanged", "devicesChanged",
                     "syncLocalOutputs", "setLocalEnabled", "recallPreset", "stopEngine", "outputsStarted", "pushModel", "volumeKeyPressed",
                     "relaunched", "putBack", "quit", "launch"]
        return Thread.callStackSymbols.compactMap { line in names.first { line.contains($0) } }
            .reduce(into: [String]()) { if $0.last != $1 { $0.append($1) } }.joined(separator: " < ")
    }

    /// How far above 0.9.4 an output is heard.
    private func over(_ output: Mac.Output) -> String {
        let ours = mac.loudness(output.uid) * max(originalOn.contains(output.uid) ? 1 : 0, app?.engine.renderers[output.uid]?.gain ?? 0)
        let then = loudnessBefore(output.uid)
        guard ours > 0, then > 0 else { return ours > then ? " heard, not in 0.9.4" : "" }
        return String(format: " %+.1f dB to 0.9.4", 20 * log10(ours / then))
    }

    var traced = false
    private var lastLine = ""
    /// Both versions' volumes, what each remembers and the Cast speaker, whenever one changed.
    private func trace() {
        func levels(_ memory: [String: Double]) -> String {
            memory.filter { $0.key.hasPrefix("usb") || $0.key == "built-in" || $0.key == "bluetooth" || $0.key == "headphones" }.sorted { $0.key < $1.key }.map { String(format: "\($0.key) %.2f", $0.value) }.joined(separator: " ")
        }
        func rounded(_ level: Double?) -> String { String(format: "%.4f", level ?? -1) }
        var parts: [String] = []
        for output in mac.outputs where output.hasVolume {
            let port = ports[output.port], ours = app?.engine.renderers[output.uid]?.gain
            let state = (output.listed ? "" : " away") + (output.muted ? " muted" : "")
            var part = String(format: "\(output.uid)\(state) %.4f (0.9.4 %.4f)", output.position, before.level[output.port] ?? -1)
            part += String(format: " last set %.2f found %.2f", port?.last ?? -1, port?.idle ?? -1)
            if let ours { part += String(format: " AudioSync plays %.1f dB", 20 * log10(max(ours, 1e-9))) }
            if originalOn.contains(output.uid) { part += " the Mac plays" }
            if rounded(model.level[output.port]) != rounded(before.level[output.port]) { part += " model \(rounded(model.level[output.port]))" }
            parts.append(part + over(output))
        }
        parts.append("default \(mac.defaultUID)\(app == nil ? ", closed" : app?.engine.isRunning == true ? ", streaming" : ", stopped")")
        if let memory = app?.localVolumeMemory {
            parts.append("remembered [\(levels(memory.remembered))] found [\(levels(memory.found))] left [\(levels(memory.left))] playing \(memory.playing.sorted())")
        }
        let then = before.memory
        parts.append("0.9.4: remembered [\(levels(then.remembered))] found [\(levels(then.found))] left [\(levels(then.left))] playing \(then.playing.sorted())")
        let cast = "cc:" + Walk.cast
        parts.append(String(format: "TV %.1f, wanted %.1f in a zone at %.0f", castLevel * 100, (ownOf(cast) ?? -1) * zoneOf(cast) / 100, zoneOf(cast)))
        let line = parts.joined(separator: "; ")
        if line != lastLine { print(String(format: "      %8.3f s ", mac.clock.now - 1000) + line) }
        lastLine = line
    }

    private func watch() {
        if comesUpAt == nil, let engine = app?.engine, engine.isRunning, !engine.startedOutputUIDs.isEmpty { comesUpAt = mac.clock.now }
        guard let watched, step >= watched else { return }
        if let uid = watchedOutput, let output = mac.output(uid) {
            let device = mac.loudness(uid), copy = app?.engine.renderers[uid]
            var sounds = Sounding(at: sounding.last?.at ?? 0, number: copy?.number, started: copy?.started == true, level: output.position,
                                  level094: before.level[output.port] ?? -1, his: ports[output.port]?.last ?? -1)
            if sounds != sounding.last {
                sounds.at = mac.clock.now
                sounding.append(sounds)
            }
            var now = Heard(at: heard.last?.at ?? 0, mac: originalOn.contains(uid) ? device : 0,
                            ours: device * (app?.engine.renderers[uid]?.gain ?? 0), volume: output.position, in094: loudnessBefore(uid),
                            volume094: before.level[output.port] ?? -1)
            if now != heard.last {
                now.at = mac.clock.now
                heard.append(now)
            }
        }
        for output in mac.outputs where output.listed {
            let playing = (app?.engine.renderers[output.uid].map { [$0.gain] } ?? [])
                + (app?.engine.leaving.filter { $0.uid == output.uid }.map(\.gain) ?? [])
            let heard = mac.loudness(output.uid) * max(originalOn.contains(output.uid) ? 1 : 0, playing.max() ?? 0)
            loudest[output.uid] = max(loudest[output.uid] ?? 0, heard)
        }
    }
    private func stand() {
        guard let watched, step >= watched, let app else { return }
        stood.append((volume: mac.output("built-in")?.position ?? 0, master: app.masterVolume))
    }

    private func checkApp(_ app: AppDelegate) {
        let engine = app.engine
        if abs(app.masterVolume - master) > 1e-6 {
            red("A", "Master isn't what was set", "\(app.masterVolume), set to \(master)")
            master = app.masterVolume
        }
        if abs(app.appModel.masterUnmute.unmuteTo - unmute.to) > 1e-6 {
            red("A", "unmuting goes elsewhere", "\(app.appModel.masterUnmute.unmuteTo), not \(unmute.to)")
        }
        for (uid, renderer) in engine.renderers {
            let expected = originalOn.contains(uid) ? 0 : localGain(uid)
            if originalOn.contains(uid) { gainsUnderTheMac += 1 } else { gainAsBefore("lc:" + uid, renderer.gain, before.gainNow(uid)) }
            guard abs(renderer.gain - expected) > 1e-6 else { continue }
            red("A", "a gain that isn't row x zone x Master" + (originalOn.contains(uid) ? " while the Mac plays there" : ""),
                "\(uid) \(renderer.gain), not \(expected)")
        }
        if let native = app.nativeAirPlay {
            for (id, level) in native.level {
                let key = "ap:native:" + id
                let expected = min(100, (ownOf(key) ?? 0) * zoneOf(key) / 100)
                if abs(level - expected) > 0.01 { red("A", "an AirPlay level that isn't row x zone", "\(id) \(level), not \(expected)") }
                gainAsBefore(key, gain(level) * gain(native.master), gain(before.networkLevel(key)) * gain(before.master))
            }
            if !native.level.isEmpty, abs(native.master - master) > 1e-6 {
                red("A", "AirPlay's Master isn't what was set", "\(native.master), not \(master)")
            }
        }
        if let cast = app.castSender, cast.live, cast.settled, app.castModel.playingDevice != nil {
            let key = "cc:" + Walk.cast, zone = zoneOf(key)
            if let volume = own[key] {
                let expected = min(100, volume * zone / 100)
                if abs(castLevel * 100 - expected) > 0.5, castAskLost {
                    count("a Cast level asked for just before its session ended is lost")
                    own[key] = zone > 0 ? castLevel * 10_000 / zone : castLevel * 100
                    before.rows[key] = own[key]
                    before.edited.remove(key)
                } else if abs(castLevel * 100 - expected) > 0.5 { red("A", "a Cast level that isn't row x zone", "\(castLevel * 100), not \(expected)") }
            } else {
                own[key] = zone > 0 ? castLevel * 10_000 / zone : castFound * 100
                // The speaker's own level, but where a zone edit had left it at another one than 0.9.4 does.
                if !before.edited.contains(key) { before.tv = zone > 0 ? castLevel : castFound }
                before.rows[key] = zone > 0 ? before.tv * 10_000 / zone : before.tv * 100
            }
            castAskLost = false
            let then = before.networkLevel(key)
            if zone > 0 { before.tv = then / 100 }
            // Held to 0.5 of 100 above.
            gainAsBefore(key, gain(abs(castLevel * 100 - then) > 0.5 ? castLevel * 100 : then) * gain(cast.master), gain(then) * gain(before.master))
            if abs(cast.master - master) > 1e-6 { red("A", "Cast's Master isn't what was set", "\(cast.master), not \(master)") }
        }
        let keys = engine.isRunning
        if (app.volumeKeyTap != nil) != keys {
            red("A", keys ? "the volume keys stay with macOS while AudioSync plays" : "the volume keys are AudioSync's while it doesn't stream", "")
        }
        if engine.isRunning, engine.originalPlays { red("C", "the Mac's sound plays while AudioSync streams", mac.defaultUID) }
        if engine.stops != stopsSeen {
            stopsSeen = engine.stops
            red("C", "the session ended by itself, and the Mac's sound came back", mac.defaultUID)
        }
    }

    /// After a rest of 3 s or more: no row plays louder than in 0.9.4.
    private func settled() {
        for output in mac.outputs where output.listed && output.hasVolume {
            jumps[output.port]?.rested = true
            guard var port = ports[output.port], !port.owed else { continue }
            if port.held { port.play = output.position } else { (port.idle, port.leftAt) = (output.position, output.position) }
            ports[output.port] = port
        }
        guard let app, app.engine.leaving.isEmpty, !app.engine.isStarting else { return }
        for output in mac.outputs where output.listed && !output.muted {
            let device = mac.loudness(output.uid), then = loudnessBefore(output.uid)
            let original = originalOn.contains(output.uid) ? device : 0
            let ours = app.engine.renderers[output.uid].map { device * $0.gain } ?? 0
            // The volume itself is judged by `unlike094`.
            let volumeThen = output.hasVolume ? Mac.loudness(at: before.level[output.port] ?? 0) : 1
            let moved = output.hasVolume && volumeThen > 0 ? max(1, Mac.loudness(at: output.position) / volumeThen) : 1
            guard volumeThen > 0, max(original, ours) > then * moved * 1.01 + 1e-9 else { continue }
            let key = "lc:" + output.uid
            let over = "\(output.uid) \(dB(max(original, ours) / then)) 0.9.4"
            if before.edited.contains(key), (before.row(key) ?? 0) < (ownOf(key) ?? 0) {
                count("louder than 0.9.4: a zone edit keeps what is heard", over: max(original, ours) / then)
            } else if before.master < master, let masterWhy {
                count("louder than 0.9.4: " + masterWhy, over: max(original, ours) / then)
            } else {
                red("D", "louder than 0.9.4, not explained", over)
            }
        }
        for (id, level) in app.nativeAirPlay?.level ?? [:] {
            let key = "ap:native:" + id
            let then = before.networkLevel(key)
            guard gain(level) * gain(master) > gain(then) * gain(before.master) * 1.01 + 1e-9 else { continue }
            let over = gain(level) * gain(master) / max(gain(then) * gain(before.master), 1e-9)
            if level > then + 1e-6 {
                count("louder than 0.9.4: a zone edit keeps what is heard", over: over)
            } else if let masterWhy {
                count("louder than 0.9.4: " + masterWhy, over: over)
            } else {
                red("D", "an AirPlay speaker louder than in 0.9.4, not explained",
                    "\(id) \(level) at Master \(master), \(then) at \(before.master) in 0.9.4")
            }
        }
    }

    // MARK: Playing an order

    func run() -> [Red] {
        mac = Mac()
        app = nil
        var dice = Dice(order.seed ^ 0xA5A5)
        let kinds: [(uid: String, name: String, transport: UInt32, hasVolume: Bool)] = [
            ("built-in", "Mac Speakers", kAudioDeviceTransportTypeBuiltIn, true), ("usb", "Desk Speakers", kAudioDeviceTransportTypeUSB, true),
            ("bluetooth", "Headset", kAudioDeviceTransportTypeBluetooth, true), ("hdmi", "Monitor", kAudioDeviceTransportTypeHDMI, false),
            ("multi", "Multi-Output Device", kAudioDeviceTransportTypeAggregate, false),
            ("headphones", "External Headphones", kAudioDeviceTransportTypeBuiltIn, true),
        ]
        for (index, kind) in kinds.enumerated() {
            var levels: [UInt32: Double] = [0: Double(dice.below(101)) / 100]
            if kind.uid == "built-in" { levels[1] = Double(dice.below(101)) / 100 }
            mac.outputs.append(Mac.Output(id: AudioDeviceID(10 + index), uid: kind.uid, name: kind.name, transport: kind.transport,
                                          hasVolume: kind.hasVolume, level: levels))
            for (source, level) in levels where kind.hasVolume {
                ports["\(kind.uid)/\(source)"] = Port(idle: level)
                for side in sides { side.level["\(kind.uid)/\(source)"] = level }
            }
        }
        for index in mac.outputs.indices {
            if mac.outputs[index].uid == "multi" { mac.outputs[index].parts = ["built-in", "usb"] }
            if mac.outputs[index].uid == "headphones" { mac.outputs[index].listed = false }
        }
        castLevel = Double(dice.below(101)) / 100
        firstSettings(&dice)
        for output in mac.outputs {
            tapeListed(output.uid)
            if !output.listed { tape("away", output.uid) }
        }
        if let kept = try? PropertyListSerialization.data(fromPropertyList: values, format: .binary, options: 0) {
            tape("settings", kept.base64EncodedString())
        }
        mac.wrote = { [unowned self] in self.wrote($0, $1) }
        mac.dice = Dice(order.seed)
        launch()
        mac.clock.pass(dice.below(2) == 0 ? 0 : 2) { check() }
        for (index, next) in order.steps.enumerated() {
            step = index
            mac.dice = Dice(next.seed)
            if app == nil, Walk.opensApp.contains(next.act) {
                launch()
                mac.clock.pass(1.2) { check() }
            }
            stepAt.append(mac.clock.now)
            if traced { print("    \(next)") }
            acting = true
            let listed = Set(mac.outputs.filter { $0.listed }.map { $0.port })
            let wasRunning = app?.engine.isRunning == true
            act(next)
            for output in mac.outputs where output.listed && !listed.contains(output.port) {
                listings[output.port, default: []].append((step: index, at: mac.clock.now))
            }
            if let app { stopsSeen = app.engine.stops }
            acting = false
            tape("acted")
            mac.clock.pass(0) { check() }
            check()
            stand()
            note(2 * index)
            mac.clock.pass(next.gap) { check() }
            countsOnAgain(next.act, wasRunning)
            for one in early[index] ?? [] { runEarly(one) }
            stand()
            if next.gap >= 3 { settled() }
            note(2 * index + 1)
            for output in mac.outputs where output.hasVolume { tape("look", output.port, before.level[output.port] ?? -1, output.position) }
            let answered = mac.outputs.map(\.readable)
            meddles?(self, index)
            for (output, was) in zip(mac.outputs, answered) where output.readable != was { tape("readable", output.uid, output.readable) }
            looked?(index)
        }
        keepTape()
        for port in jumps.keys.sorted() { landed(port) }
        mac.wrote = { _, _ in }
        mac.clock.clear()
        app = nil
        return reds
    }

    /// The settings the order starts from: a 0.9.4 file, in one of three orders one a 0.9.5 build has opened since.
    private func firstSettings(_ dice: inout Dice) {
        values = [AppSettings.Keys.presetsMigrated: true, AppSettings.Keys.zonesMigrated: true, AppSettings.Keys.localDelaysMigrated: true]
        let store = makeStore()
        if let opening { return open(opening, store) }
        for speaker in ["built-in", "headphones", "usb", "bluetooth", "hdmi", "kitchen", "hall"] where dice.below(3) > 0 { own[key(speaker)] = dice.position() }
        zones = [KeptZone(id: "z1", members: [key("kitchen"), key("built-in")], volume: dice.position()),
                 KeptZone(id: "z2", members: [key("usb")], volume: dice.position())]
        master = dice.below(4) == 0 ? 100 : dice.position()
        for number in 0..<dice.below(3) {
            var members: [KeptPreset.Member] = []
            for speaker in Walk.speakers where dice.below(2) == 0 {
                let volume = dice.position()
                members.append(KeptPreset.Member(key: key(speaker), own: volume, before: volume))
            }
            guard !members.isEmpty else { continue }
            var stored: [String: Double] = [:]
            for zone in zones where members.contains(where: { zone.members.contains($0.key) }) { stored[zone.id] = dice.position() }
            presets.append(KeptPreset(id: "old\(number)", members: members, zones: stored, master: dice.position()))
        }
        if usbUnsaved {
            own["lc:usb"] = nil
            zones.removeAll { $0.members.contains("lc:usb") }
            presets = []
            store.save(ids: [], forKey: AppSettings.Keys.metSpeakers)
        }
        writeSettings(store)
        store.save(master: master)
        if !usbUnsaved, dice.below(3) == 0 { openedBy095(store, &dice) }
        (before.rows, before.groups) = (own, zones)
        before.master = master
        before.unmute = unmute
    }

    /// The settings as 0.9.4 writes them.
    private func writeSettings(_ store: SettingsStore) {
        var local: [String: Double] = [:], network: [String: Double] = [:]
        for uid in ["built-in", "headphones", "usb", "bluetooth", "hdmi"] { local[uid] = own["lc:" + uid] }
        for id in Walk.airPlay { network["native:" + id] = own["ap:native:" + id] }
        store.save(levels: local, forKey: AppSettings.Keys.localVolumes)
        store.save(levels: network, forKey: AppSettings.Keys.airplayVolumes)
        store.save(zones: zones.map { SpeakerZone(id: $0.id, name: $0.id, members: $0.members, volume: $0.volume) })
        store.save(presets: presets.map { preset in
            SpeakerPreset(id: preset.id, name: preset.id,
                          members: preset.members.map { SpeakerPreset.Member(key: $0.key, volume: $0.own) },
                          zones: preset.zones.sorted { $0.key < $1.key }.map { SpeakerPreset.ZoneVolume(id: $0.key, volume: $0.value) },
                          master: preset.master, gains: Equalizer.Settings().gains)
        })
    }
    /// Every speaker of `opening` on, and each output with a volume it played at, another than it has now.
    private func open(_ opening: Opening, _ store: SettingsStore) {
        (own, zones, presets, master) = (opening.rows, opening.zones, opening.presets, opening.master)
        castLevel = opening.level(of: "cc:" + Walk.cast) / 100
        writeSettings(store)
        values[AppSettings.Keys.master] = master
        store.save(ids: Set(["built-in", "usb"]), forKey: AppSettings.Keys.enabledLocal)
        store.save(ids: Set(Walk.airPlay.map { "native:" + $0 }), forKey: AppSettings.Keys.enabledAirPlay)
        store.save(cast: Walk.cast)
        let played = ["built-in": 0.45, "usb": 0.35]
        var left: [String: Double] = [:]
        for (uid, level) in played {
            left[uid] = ports[uid + "/0"]?.idle
            ports[uid + "/0"]?.play = level
            ports[uid + "/0"]?.leftAt = left[uid]
        }
        store.save(levels: played, forKey: AppSettings.Keys.systemVolumesRemembered)
        store.save(levels: left, forKey: AppSettings.Keys.systemVolumesLeft)
        for side in sides { side.memory = Before.LocalVolumeMemory(remembered: played, found: [:], left: left) }
        (before.rows, before.groups) = (own, zones)
        before.master = master
        before.unmute = unmute
    }

    /// What a 0.9.5 build leaves (S413, S516), which 0.9.6 takes back once.
    private func openedBy095(_ store: SettingsStore, _ dice: inout Dice) {
        SystemMaster.isOn = true
        store.keepOldPresets()
        var folded = store.load().foldedPresets
        SystemMaster.isOn = false
        if dice.below(2) == 0 {
            for p in folded.indices {
                for m in folded[p].members.indices where folded[p].members[m].key == "lc:built-in" { folded[p].members[m].volume = dice.position() }
            }
            let silent = dice.below(3) == 0
            let last = MasterMemory.Last(kDb: 0, anchorDb: 0, gainDb: 20 * log10(gain(master)), position: 0.9, silent: silent,
                                         output: "built-in", systemVolume: true)
            store.save(masterMemory: MasterMemory(last: last, folded: ["built-in"]))
            if silent {
                unmute.mutedFrom = master
                master = 0
                store.save(master: 0)
            }
        }
        store.save(presets: folded)
    }

    private func makeStore() -> SettingsStore {
        SettingsStore(read: { [unowned self] in self.values[$0] }, write: { [unowned self] in self.values[$1] = $0 })
    }

    /// The steps nobody can take without AudioSync open.
    private static let opensApp: Set<Step.Act> = [.start, .on, .off, .preset, .savePreset, .row, .zone, .join, .leave, .delete, .master, .mute]

    private func launch() {
        guard app == nil else { return }
        tape("launch")
        let saved = unmute.to
        let new = AppDelegate(makeStore())
        app = new
        stopsSeen = 0
        published = 100
        unmute = Unmute(heard: 50, mutedFrom: saved)
        // From a 0.9.5 file it is worked out of a gain, a hair off.
        if abs(new.appModel.masterUnmute.unmuteTo - saved) < 1e-6 { unmute.mutedFrom = new.appModel.masterUnmute.unmuteTo }
        if master != published {
            published = master
            unmute.moved(master)
        }
        own["cc:" + Walk.cast] = nil
        before.rows["cc:" + Walk.cast] = nil
        usbBefore = nil
        let unmuteBefore = before.unmute.to
        for side in sides { side.relaunched() }
        if before.unmute.to != unmuteBefore { masterWhy = "it forgot the unmute level at a relaunch" }
        new.launch()
        for output in mac.outputs where output.listed { ports[output.port]?.owed = false }
    }

    private func leave(killed: Bool) {
        guard let old = app else { return }
        tape(killed ? "kill" : "quit")
        if killed {
            killedAt = mac.clock.now
            for output in mac.outputs where output.hasVolume {
                guard var port = ports[output.port], port.held || abs(output.position - port.idle) > Walk.near else { continue }
                if port.held { port.leftAt = port.idle }
                (port.held, port.owed) = (false, true)
                ports[output.port] = port
            }
        } else {
            old.quit()
            follow()
            for side in sides { side.putBack(old, side.memory.playing) }
            for output in mac.outputs where output.hasVolume && !output.listed {
                if let port = ports[output.port], abs(output.position - port.idle) > Walk.near { ports[output.port]?.owed = true }
            }
        }
        for side in sides { side.ended() }
        mac.clock.clear()
        mac.listeners = [:]
        app = nil
        wasRunning = false
    }

    private func act(_ step: Step) {
        let speaker = Walk.speakers[step.pick % Walk.speakers.count]
        let position = step.value < 0.08 ? 0 : (step.value * 100).rounded()
        switch step.act {
        case .start:
            tape("start")
            app?.startEngine(origin: .user)
        case .stop:
            tape("stop")
            app?.stopEngine(.powerSwitch)
            app?.pushModel()
        case .quit: leave(killed: false)
        case .kill: leave(killed: true)
        case .launch: launch()
        case .master:
            setMaster(position)
            before.setMaster(position)
            if before.unmute.to == unmute.to { masterWhy = nil }
            app?.appModel.actions.setMaster(position, .slider)
        case .mute:
            unmute.muting(published)
            setMaster(Walk.after(.mute, master, unmute.to))
            before.unmute.muting(before.master)
            before.setMaster(Walk.after(.mute, before.master, before.unmute.to))
            app?.appModel.toggleMasterMute()
        case .keyUp: press(.up)
        case .keyDown: press(.down)
        case .keyMute: press(.mute)
        case .row: moveRow(speaker, position)
        case .zone:
            guard !zones.isEmpty else { return }
            let index = step.pick % zones.count
            zones[index].volume = position
            before.groups[index].volume = position
            app?.setZoneVolume(zones[index].id, position)
        case .join:
            guard !zones.isEmpty else { return }
            let index = step.pick / 7 % zones.count, key = self.key(speaker)
            changeZones { zones in
                for z in zones.indices { zones[z].members.removeAll { $0 == key } }
                zones[index].members.append(key)
            }
            app?.moveToZone(key, zones[index].id)
        case .leave:
            let key = self.key(speaker)
            changeZones { zones in
                for z in zones.indices { zones[z].members.removeAll { $0 == key } }
            }
            app?.removeFromZone(key)
        case .delete:
            guard let app, let id = zones.first?.id else { return }
            changeZones { $0.removeFirst() }
            app.changeZones(app.zones.filter { $0.id != id })
            app.pushModel()
        case .macVolume: userSet(macOutput(step.pick), Double(Int(step.value * 101)) / 100)
        case .slider:
            let uid = macOutput(step.pick), level = Double(Int(step.value * 101)) / 100
            guard let app, let output = mac.output(uid), output.listed, output.hasVolume else { return }
            userSet(uid, level, taped: false)
            tape("slide", uid, level)
            sliding = true
            app.setSystemVolume(uid, level)
            sliding = false
            for side in sides { side.slide(uid, level) }
        case .macMute:
            guard let index = mac.index(of: macOutput(step.pick)), mac.outputs[index].listed, mac.outputs[index].hasVolume else { return }
            tape("mute", mac.outputs[index].uid)
            mac.outputs[index].muted.toggle()
            told(mac.outputs[index].id)
        case .on, .off: switchSpeaker(speaker, step.act == .on)
        case .unplug: unplug(step.pick % 3 == 0 ? "bluetooth" : step.pick % 3 == 1 ? "hdmi" : usb)
        case .plug:
            guard let uid = ["bluetooth", "hdmi", usb].first(where: { mac.output($0)?.listed == false }), let index = mac.index(of: uid) else { return }
            turnedAway(uid)
            mac.outputs[index].listed = true
            mac.outputs[index].id += 100
            tapeListed(mac.outputs[index].uid)
            app?.devicesChanged()
            mac.clock.after(0.5) { [weak self] in self?.answers(uid) }
            if step.value < 0.4 { setDefault(uid) }
        case .plugElsewhere: plugElsewhere(step)
        case .plugBack, .plugAgain:
            let port = step.act == .plugBack ? "usb" : "usb\(usbCount)"
            guard usb != port, let index = mac.index(of: port) else { return }
            unplug(usb)
            if app?.localDevices[usb] != nil { usbBefore = usb }
            usb = port
            mac.outputs[index].listed = true
            mac.outputs[index].id = (mac.outputs.map(\.id).max() ?? 0) + 100
            tapeListed(port)
            app?.devicesChanged()
        case .defaultOutput:
            let listed = mac.outputs.filter(\.listed)
            // A value over 1: AudioSync is told that much later.
            setDefault(listed[step.pick % listed.count].uid, toldAfter: max(0, step.value - 1))
        case .jack where !oneJack:
            guard let index = mac.index(of: "headphones") else { return }
            if mac.outputs[index].listed { return unplug("headphones") }
            turnedAway("headphones")
            mac.outputs[index].listed = true
            mac.outputs[index].id += 100
            tapeListed(mac.outputs[index].uid)
            app?.devicesChanged()
            mac.clock.after(0.5) { [weak self] in self?.answers("headphones") }
            if step.value < 0.85 { setDefault("headphones") }
        case .jack:
            guard let index = mac.index(of: "built-in") else { return }
            mac.outputs[index].source = 1 - mac.outputs[index].source
            told(mac.outputs[index].id)
            app?.defaultOutputChanged()
            app?.pushModel()
        case .networkAway:
            let id = Walk.airPlay[step.pick % 2]
            guard away.insert(id).inserted else { return }
            app?.speakerState(id, step.value < 0.5 ? .unannounced : .retrying)
        case .networkBack:
            guard let id = away.sorted().first else { return }
            away.remove(id)
            app?.nativeAirPlay?.arrive(id, after: draws("\(id) back", 0.1, 1))
        case .savePreset: savePreset("new\(presets.count)-\(step.pick)")
        case .preset: choosePreset(step.pick)
        case .wake:
            if step.pick == 2, let index = mac.index(of: usb), mac.outputs[index].listed {
                unplug(usb)
                mac.outputs[index].listed = true
                mac.outputs[index].id += 100
                tapeListed(usb)
                app?.devicesChanged()
            }
            tape("wake")
            app?.reconcileLocal(keepListed: true)
        case .restart:
            tape("restart", step.value, step.pick)
            app?.restart(after: step.value, refused: step.pick)
        case .captureLost:
            app?.captureLost()
        }
    }

    private func macOutput(_ pick: Int) -> String { ["built-in", usb, "bluetooth", mac.defaultUID][pick % 4] }

    private func setDefault(_ uid: String, toldAfter late: Double = 0) {
        guard mac.defaultUID != uid else { return }
        mac.defaultUID = uid
        noted("the default output", Double(mac.index(of: uid) ?? -1))
        tape("default", uid)
        mac.clock.after(late) { app?.defaultOutputChanged() }
    }

    private func unplug(_ uid: String) {
        guard let index = mac.index(of: uid), mac.outputs[index].listed else { return }
        let port = mac.outputs[index].port
        ports[port]?.wentAway = true
        goesAway = true
        tape("gone", uid)
        ports[port]?.goneAt = mac.clock.now
        if ports[port]?.held == true { ports[port]?.away = true }
        mac.outputs[index].listed = false
        mac.listeners[mac.outputs[index].id] = nil
        if mac.defaultUID == uid { setDefault("built-in") }
        app?.engine.lost(uid)
        app?.devicesChanged()
    }

    /// The volumes an unplugged output had before in this order: before the Start, last played, and left at a Stop in both versions.
    private func earlier(_ output: Mac.Output) -> [(name: String, level: Double)] {
        let port = ports[output.port], left = app?.localVolumeMemory.left[output.uid], then = before.memory.left[output.uid]
        let all = [("before the Start", port?.idle), ("last played", port?.play), ("left at a Stop", left), ("left at a Stop", then)]
        return all.compactMap { name, level in level.map { (name: name, level: $0) } }
    }
    /// The volume `uid` comes back at: half of the time one it had before, else the one it left with or any other.
    private func turnedAway(_ uid: String) {
        guard order.othersTurnIt, let output = mac.output(uid), output.hasVolume else { return }
        let turned: (level: Double?, refused: Bool)
        if let replays {
            turned = replays.returns[step] ?? (level: nil, refused: false)
        } else {
            var dice = Dice(order.steps[step].seed ^ 0x5EED), level: Double?
            let before = earlier(output), draw = dice.below(4)
            if draw < 2, !before.isEmpty { level = before[dice.below(before.count)].level } else if draw == 2 { level = Double(dice.below(101)) / 100 }
            turned = (level: level, refused: dice.below(8) == 0)
            course.returns[step] = turned
        }
        noted("\(uid)'s volume as it returns", turned.level ?? -1)
        noted("\(uid)'s refused start", turned.refused ? 1 : 0)
        if let level = turned.level {
            comesBack(uid, at: level)
        } else {
            cameBack.append(Set(earlier(output).filter { abs($0.level - output.position) < Walk.near }.map(\.name)))
        }
        if turned.refused { refusesOnce(uid) }
    }
    /// The first start of `uid` once it is back will be refused, with its volume unreadable.
    func refusesOnce(_ uid: String) {
        guard let index = mac.index(of: uid) else { return }
        mac.outputs[index].refuses = true
        mac.outputs[index].readable = false
    }
    /// Another app holds `uid`: its next start is refused, its volume still answers.
    func isHeld(_ uid: String) {
        guard let index = mac.index(of: uid) else { return }
        mac.outputs[index].refuses = true
        tape("refuses", uid)
    }
    /// One that nothing started within 0.5 s of its return, or that the user sets, starts as any other.
    private func answers(_ uid: String) {
        guard let index = mac.index(of: uid), mac.outputs[index].refuses else { return }
        mac.outputs[index].refuses = false
        mac.outputs[index].readable = true
        tape("answers", uid)
    }
    private(set) var cameBack: [Set<String>] = []
    /// Another device set `uid` to `level` while it was away.
    func comesBack(_ uid: String, at level: Double) {
        guard let index = mac.index(of: uid), !mac.outputs[index].listed, var port = ports[mac.outputs[index].port] else { return }
        let output = mac.outputs[index]
        cameBack.append(Set(earlier(output).filter { abs($0.level - level) < Walk.near }.map(\.name)))
        for side in sides { side.level[output.port] = level }
        ports[output.port]?.came = level
        port.came = level
        tape("set", uid, level)
        // A set unmutes; nothing else set it, so it stays muted.
        if output.muted, level > 0 { tape("mute", uid) }
        guard abs(output.position - level) > Walk.near else { return }
        if port.away, app?.engine.isRunning == true, mac.clock.now - port.goneAt < LocalVolumeMemory.putBackAfterS {
            port.play = level
        } else {
            (port.idle, port.owed) = (level, false)
        }
        ports[output.port] = port
        mac.outputs[index].level[output.source] = level
    }

    /// The USB speaker under a new UID, with the volume it was left at or, for an even pick, one the port has of its own.
    private func plugElsewhere(_ step: Step) {
        let ownLevel = step.pick % 2 == 0
        unplug(usb)
        guard let was = mac.output(usb) else { return }
        if app?.localDevices[usb] != nil { usbBefore = usb }
        var portsOwn = Double(Int(step.value * 101)) / 100
        if order.othersTurnIt {
            var dice = Dice(step.seed ^ 0x5EED)
            let before = earlier(was)
            if ownLevel, !before.isEmpty, dice.below(2) == 0 { portsOwn = before[dice.below(before.count)].level }
            let level = ownLevel ? portsOwn : was.position
            cameBack.append(Set(before.filter { abs($0.level - level) < Walk.near }.map(\.name)))
        }
        let level = replays?.arrivals[self.step] ?? (ownLevel ? portsOwn : was.position)
        course.arrivals[self.step] = level
        noted("the volume in another port", level)
        usbCount += 1
        usb = "usb\(usbCount)"
        var new = Mac.Output(id: was.id + 100, uid: usb, name: was.name, transport: was.transport,
                             level: [0: level])
        new.muted = was.muted
        mac.outputs.append(new)
        var port = Port(idle: level)
        if !ownLevel, let old = ports[was.port] {
            (port.last, port.set) = (old.last, old.set)
        }
        (port.wentAway, port.came) = (true, level)
        ports[new.port] = port
        // One that keeps its volume keeps each version's own.
        for side in sides { side.level[new.port] = ownLevel ? level : side.level[was.port] ?? level }
        tapeListed(usb)
        app?.devicesChanged()
    }

    private func press(_ key: VolumeKeys.Key) {
        let running = app?.engine.isRunning == true
        streamedAtKey = running
        noted("a key while AudioSync streams", running ? 1 : 0)
        if running {
            if key == .mute { before.unmute.muting(before.master) } else { before.unmute.moved(before.master) }
            before.setMaster(Walk.after(key, before.master, before.unmute.to))
        }
        if let tap = app?.volumeKeyTap {
            if key == .mute { unmute.muting(published) } else { unmute.moved(published) }
            setMaster(Walk.after(key, master, unmute.to))
            if !running { tape("pushes") }
            tap.deliver(key)
            return
        }
        guard let output = mac.listedDefault, output.hasVolume, let index = mac.index(of: output.uid) else { return }
        let up: (Double) -> Double = { min(1, $0 + 0.0625) }, down: (Double) -> Double = { max(0, $0 - 0.0625) }
        switch key {
        case .up: userSet(output.uid, up(output.position), then: running ? nil : up)
        case .down: userSet(output.uid, down(output.position), then: running ? nil : down)
        case .mute:
            tape("mute", output.uid)
            mac.outputs[index].muted.toggle()
            told(output.id)
        }
    }

    private func moveRow(_ speaker: String, _ position: Double) {
        let key = self.key(speaker), zone = zoneOf(key)
        if key.hasPrefix("lc:") {
            own[key] = position
            before.rows[key] = position
            before.edited.remove(key)
            tape("level", uid(speaker), position)
            app?.setLocalVolume(uid(speaker), position)
            return
        }
        if zone > 0 {
            own[key] = position * 100 / zone
            before.rows[key] = own[key]
            before.edited.remove(key)
        }
        if speaker == Walk.cast { app?.setCastVolume("cast:" + speaker, position) } else { app?.setNativeAirPlayVolume("native:" + speaker, position) }
    }

    private func switchSpeaker(_ speaker: String, _ on: Bool) {
        guard let app else { return }
        if speaker == Walk.cast || Walk.airPlay.contains(speaker) {
            tape("network", speaker, on)
        } else if app.localOrder.contains(uid(speaker)) {
            tape("row", uid(speaker), on)
        }
        if speaker == Walk.cast {
            app.setCastEnabled("cast:" + speaker, on)
        } else if Walk.airPlay.contains(speaker) {
            app.setNativeAirPlayEnabled("native:" + speaker, on)
        } else if app.localOrder.contains(uid(speaker)) {
            app.setLocalEnabled(uid(speaker), on)
        }
    }

    private func savePreset(_ id: String) {
        guard let app else { return }
        let on = app.speakersOnNow().filter { $0.facts.listed }.map(\.key)
        app.savePreset(id)
        guard !on.isEmpty else { return }
        var stored: [String: Double] = [:]
        for zone in zones where on.contains(where: { zone.members.contains($0) }) { stored[zone.id] = zone.volume }
        let members = on.map { KeptPreset.Member(key: $0, own: ownOf($0), before: before.row($0)) }
        presets.append(KeptPreset(id: id, members: members, zones: stored, master: master))
    }

    private func choosePreset(_ pick: Int) {
        guard let app, !presets.isEmpty else { return }
        let preset = presets[pick % presets.count]
        let listed = Set(preset.members.map(\.key).filter { app.memberState($0)?.found == true })
        if !listed.isEmpty {
            setMaster(preset.master)
            before.setMaster(preset.master)
            if before.unmute.to == unmute.to { masterWhy = nil }
            for z in zones.indices {
                zones[z].volume = preset.zones[zones[z].id] ?? zones[z].volume
                before.groups[z].volume = zones[z].volume
            }
            for member in preset.members where listed.contains(member.key) {
                guard let volume = member.own else { continue }
                own[member.key] = volume
                before.rows[member.key] = member.before
                if member.before == volume { before.edited.remove(member.key) } else { before.edited.insert(member.key) }
            }
        }
        app.recallPreset(preset.id, from: .app)
    }
}

// MARK: Running

SystemMaster.isOn = false
/// The speakers and the headphone jack as one output with two volumes, as on Macs before 2018; its orders are counted apart.
/// Where the acts of the orders played are written, for the program built inside v0.9.4; nil: nowhere.
let tapeFile: FileHandle? = Foundation.ProcessInfo.processInfo.environment["ORDERS_TAPE"].flatMap { path in
    FileManager.default.createFile(atPath: path, contents: nil) ? FileHandle(forWritingAtPath: path) : nil
}
let oneJack = Foundation.ProcessInfo.processInfo.environment["ORDERS_JACK"] == "one"
var walk = Walk(Order(seed: 0))

func play(_ order: Order) -> [Red] {
    let played = Walk(order)
    walk = played
    return judged(played)
}

/// The three known ways a volume ends, or stands once nothing fades after a Stop, louder than in 0.9.4 and than the user's last level, each told by
/// what the user did in that order. Anything else is red, and so are these while switched off.
enum KnownLouder: String, CaseIterable {
    case changedBack = "a change between the two let-goes left at the own volume, then a Start"
    case setInAStart = "a change while a start was under way, the own volume back at its Stop or Quit"
    case ownByAChange = "a change between the two let-goes, found by the next Start as the own volume and given back after it"
    func explains(_ played: Walk, _ port: String, _ moment: Walk.Moment) -> Bool {
        switch self {
        case .changedBack: return played.changedBackBeforeAStart(port, by: moment)
        case .setInAStart: return played.ownBackOverAStartsChange(port, by: moment)
        case .ownByAChange: return played.ownByAChangeBeforeAStart(port, by: moment)
        }
    }
}
/// Why a speaker's gain can be another than 0.9.4's, each told by what the user did. Any other cause is red, and so are these while switched off.
enum KnownGain: String, CaseIterable {
    case zoneEdit = "a zone edit keeps what is heard, where 0.9.4 keeps the row (S518)"
    case unmute = "0.9.4 forgot the unmute level at a relaunch"
}
var knownGains = Set(KnownGain.allCases), gainTally = (looks: 0, others: [KnownGain: (looks: Int, orders: Int)](), underTheMac: 0)
let gainNot094s = "a gain that v0.9.4's own code doesn't give", louderWhilePlaying = "louder than in 0.9.4 for a moment while AudioSync plays"
/// For a proof: a change at the time a moment is looked at counts for that moment, whatever its step.
var setsByTime = false
var knownLouder = Set(KnownLouder.allCases), louderOrders: [KnownLouder: [String]] = [:], louderMoments: [KnownLouder: [String]] = [:]
/// The scenes, by title, and the orders, by seed, that carry each cause.
var louderIn: [KnownLouder: Set<String>] = [:]
let louderThanBoth = "the Mac's volume is louder than in 0.9.4 and than the user's last level, at the end or once nothing fades"

/// What is louder than both in `played` at its end, or where AudioSync doesn't play and nothing fades.
func louderThanBothReds(_ played: Walk) -> [Red] {
    var reds: [Red] = []
    for (port, all) in played.moments.sorted(by: { $0.key < $1.key }) {
        guard let end = all.last else { continue }
        var said: Set<KnownLouder> = [], isRed = false
        for moment in all where (moment.rests || moment.key == end.key) && moment.now > max(moment.tag, moment.his) + Walk.near {
            let what = String(format: "\(port) at %.4f, %.4f in 0.9.4, set to %.4f last, %.2f s, step %d; ends at %.4f, %.4f in 0.9.4",
                              moment.now, moment.tag, moment.his, moment.at - 1000, moment.key / 2, end.now, end.tag)
            if let known = KnownLouder.allCases.first(where: { knownLouder.contains($0) && $0.explains(played, port, moment) }) {
                louderIn[known, default: []].insert(played.title ?? "seed \(played.order.seed)")
                if said.insert(known).inserted { louderOrders[known, default: []].append("\(played.title ?? "seed \(played.order.seed)"), " + what) }
            } else if !isRed {
                isRed = true
                reds.append(Red(rule: "D", cause: louderThanBoth, detail: what, step: moment.key / 2, port: port, at: moment.at))
            }
        }
    }
    return reds
}
/// The orders and scenes played against the tag's functions.
var held = (orders: 0, looks: 0)
var onAgainAfterADefault: [String] = []
/// Those played again with 0.9.4's let-go early, their choices, how many took one the order didn't, and how many had one more or less in the last step.
var playedAgain = (all: 0, choices: 0, other: 0, dueAfterTheEnd: [String]())
func printHeld() {
    print("  by hand for v0.9.4's functions, all in Tests/ordertest.swift: the clock its queue and uptime read, the stored levels, each output's volume,")
    print("    the set-up of DeviceVolumes, the reading back at a launch and the list of its timers; the outputs, the rows, the engine's running and what")
    print("    may play are AudioSync's in this test")
    print("  played against v0.9.4's own functions: \(held.orders) orders and scenes, \(held.looks) looks")
    print("  played again with 0.9.4's let-go early: \(playedAgain.all), \(playedAgain.choices) choices, another than the order's own in \(playedAgain.other)")
    print("    one more or one less within the last step only, not red: \(playedAgain.dueAfterTheEnd.count)")
    for one in playedAgain.dueAfterTheEnd { print("      " + one) }
    print("  another default output picked, the last speaker off, one on again: in \(onAgainAfterADefault.count) orders and scenes"
        + (onAgainAfterADefault.isEmpty ? "" : ", " + onAgainAfterADefault.prefix(3).joined(separator: "; ")))
    print("  every speaker's gain, or network level x Master, against v0.9.4's own code on its own rows, zones and Master, at every look: \(gainTally.looks)")
    for cause in KnownGain.allCases {
        let other = gainTally.others[cause] ?? (looks: 0, orders: 0)
        print("    another one, \(cause.rawValue): \(other.looks) looks in \(other.orders) orders")
    }
    print("    AudioSync's sound at 0 while the Mac's own still plays there, not compared: \(gainTally.underTheMac) looks")
    for known in KnownLouder.allCases {
        let orders = louderOrders[known] ?? [], all = louderIn[known] ?? [], seeds = all.filter { $0.hasPrefix("seed ") }.count
        print("  louder than in 0.9.4 and than the user's last level, \(known.rawValue): \(all.count - seeds) scenes, \(seeds) orders")
        for one in orders { print("      " + one) }
        for one in louderMoments[known] ?? [] { print("      for a moment: " + one) }
    }
}

/// What is red in `played`: the Mac's volumes by the two jobs, the rest by the checks as it ran.
func judged(_ played: Walk) -> [Red] {
    let reds = played.run(), its = mac
    held.orders += 1
    held.looks += played.looks
    if played.onAgainAfterADefault > 0 { onAgainAfterADefault.append(played.title ?? "seed \(played.order.seed)") }
    gainTally.looks += played.gainLooks
    gainTally.underTheMac += played.gainsUnderTheMac
    for (cause, looks) in played.otherGains {
        let so = gainTally.others[cause] ?? (looks: 0, orders: 0)
        gainTally.others[cause] = (looks: so.looks + looks, orders: so.orders + 1)
    }
    for line in played.passed {
        let port = played.moments.keys.first { line.contains("\($0) at ") } ?? ""
        print("  passed, louder than 0.9.4 and the last level set: \(played.title ?? "seed \(played.order.seed)"), " + line + played.endsAt(port))
    }
    defer { (mac, walk) = (its, played) }
    return (played.offModel.sorted { $0.key < $1.key }.map { $0.value } + unlike094(played) + louderThanBothReds(played) + reds).map { red in
        var red = red
        if let port = red.port { red.detail += played.fades(port, until: red.at) }
        return red
    }
}

/// Job 2, against 0.9.4 as it is on the same order. An output is as 0.9.4 at every step; or 0.9.4 does the same with its own let-go run once
/// before the next act; or only the let-go at the fade's end explains it, and then it is red where louder than both 0.9.4 and the user's last level.
func unlike094(_ played: Walk) -> [Red] {
    var reds: [Red] = []
    for (port, all) in played.moments.sorted(by: { $0.key < $1.key }) {
        let brief = played.brief.filter { $0.red.port == port }
        /// The moments above the user's last level that no known way explains, while AudioSync plays or, with `stopped`, at any time.
        func aboveHis(stopped: Bool = false) -> [Red] {
            brief.filter { one in
                guard one.aboveHis, one.streaming || stopped else { return false }
                let moment = Walk.Moment(key: 2 * one.red.step, now: one.level, then: -1, his: -1, came: nil, at: one.red.at, fading: false, wrong: [], tag: -1,
                                         inAStart: false, rests: !one.streaming,
                                         sets: played.ports[port]?.set.filter { $0.at <= one.red.at }.count ?? 0)
                guard let known = KnownLouder.allCases.first(where: { knownLouder.contains($0) && $0.explains(played, port, moment) }) else { return true }
                louderIn[known, default: []].insert(played.title ?? "seed \(played.order.seed)")
                louderMoments[known, default: []].append("\(played.title ?? "seed \(played.order.seed)"), " + one.red.detail + played.endsAt(port))
                return false
            }.map { $0.red }
        }
        func apart(_ level: (Walk.Moment) -> Double) -> [Walk.Moment] { all.filter { abs(level($0) - $0.then) > Walk.near } }
        let wrong = Rule.wrong.indices.filter { index in !apart { $0.wrong[index] }.isEmpty }, ours = apart { $0.now }
        var then: [Int: Double] = [:], acts: [Int] = []
        if !(ours.isEmpty && wrong.isEmpty), let found = shifted(played, port) {
            let again = played.replay(found.early)
            walk = again
            _ = again.run()
            walk = played
            playedAgain.all += 1
            playedAgain.choices += again.choices.count
            if let other = again.otherwise(than: played) {
                playedAgain.other += 1
                reds.append(Red(rule: "test", cause: "an order played again took another choice", detail: other.detail, step: other.step))
            }
            if again.dueAfterTheEnd { playedAgain.dueAfterTheEnd.append("\(played.title ?? "seed \(played.order.seed)"), \(port)" + played.endsAt(port)) }
            then = Dictionary(uniqueKeysWithValues: (again.moments[port] ?? []).map { ($0.key, $0.then) })
            acts = found.acts
        }
        func fits(_ moment: Walk.Moment, _ level: Double) -> Bool {
            func at(_ key: Int?) -> Bool { key.flatMap { then[$0] }.map { abs($0 - level) <= Walk.near } ?? false }
            if at(moment.key) { return true }
            // The fade is still going where that let-go has already run: the volume of before.
            let before = acts.last { $0 <= moment.key / 2 }.map { 2 * $0 - 2 }
            return !acts.isEmpty && moment.fading && (abs(level - moment.then) <= Walk.near || at(moment.key / 2 * 2) || at(before))
        }
        func harms(_ level: (Walk.Moment) -> Double) -> Walk.Moment? {
            guard !all.allSatisfy({ fits($0, level($0)) }) else { return nil }
            return all.first { level($0) > max($0.then, $0.his) + Walk.near }
        }
        for index in wrong where harms({ $0.wrong[index] }) != nil { played.wrongHarm.insert(index) }
        if ours.isEmpty {
            for one in brief where one.streaming && !one.aboveHis {
                played.count("louder than 0.9.4 for a moment while AudioSync plays, equal as each step ends", over: one.over)
            }
            reds += brief.filter { !$0.streaming }.map { $0.red } + aboveHis()
        } else if all.allSatisfy({ fits($0, $0.now) }) {
            played.later[port] = ours
            reds += aboveHis(stopped: true)
        } else {
            played.onlyLetGo[port] = ours
            if let harm = harms({ $0.now }) {
                let when = harm.key % 2 == 0 ? "right after" : "at the end of"
                reds.append(Red(rule: "D", cause: "the Mac's volume is louder than in 0.9.4 and than the user's last level, by the let-go alone",
                                detail: String(format: "%.2f s, \(when) step \(harm.key / 2): \(port) at %.4f, %.4f in 0.9.4, set to %.4f last",
                                               harm.at - 1000, harm.now, harm.then, harm.his),
                                step: harm.key / 2, port: port, at: harm.at))
            }
            reds += brief.filter { !$0.streaming && $0.aboveHis }.map { $0.red } + aboveHis()
        }
        if played.traced, !acts.isEmpty { print("    0.9.4's let-go of \(port) run once before step \(acts.map { "\($0)" }.joined(separator: ", "))") }
    }
    return reds
}

/// The model's let-goes of `port` whose next act comes before 0.9.4's own, by the step after whose gap that one runs once, and those next acts.
/// An act inside the fade stays, all but a start, which waits for its end. Later acts and everything else pending keep their distance, so this is
/// 0.9.4 on the order with that act half a second later. Nil when there is none.
func shifted(_ played: Walk, _ port: String) -> (early: [Int: [Walk.LetGo]], acts: [Int])? {
    var early: [Int: [Walk.LetGo]] = [:], acts: [Int] = []
    let steps = played.order.steps, at = played.stepAt
    for one in played.letGoes[port] ?? [] {
        let next = steps.indices.first { index in
            index > one.stopStep && (played.startSteps.contains(index) || at[index] >= one.at)
        } ?? steps.count
        let comes = next < steps.count ? at[next] : at[next - 1] + steps[next - 1].gap
        guard comes < one.due - 1e-9 else { continue }
        var goes = one
        goes.wait = max(0, one.at - comes)
        early[next - 1, default: []].append(goes)
        acts.append(next)
    }
    return acts.isEmpty ? nil : (early: early, acts: acts)
}

/// The order without every step the red `title` doesn't need.
func shrunk(_ order: Order, _ title: String) -> (order: Order, red: Red)? {
    func found(_ order: Order) -> Red? { play(order).first { $0.title == title } }
    guard var red = found(order) else { return nil }
    var order = order
    order.steps = Array(order.steps.prefix(red.step + 1))
    var again = true
    while again {
        again = false
        for index in order.steps.indices.reversed() {
            var shorter = order
            shorter.steps.remove(at: index)
            if let still = found(shorter) {
                order = shorter
                red = still
                again = true
            }
        }
    }
    return (order: order, red: red)
}

/// A volume key pressed from 0.1 s before the first speaker is heard to 0.5 s after: as in 0.9.4 it moves Master while
/// AudioSync streams and the Mac's volume otherwise, and nothing plays more than one key step louder than without it. Returns what is red.
func keyWhileASpeakerComesUp() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    func played(_ scene: Scene, _ seed: UInt64) -> Walk {
        var order = Order(seed: seed), dice = Dice(seed)
        order.steps = scene.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        let new = Walk(order)
        new.watched = scene.count - 1
        walk = new
        for red in judged(new) { reds.append("\(red.title), \(red.detail)") }
        return new
    }
    for (speaker, name) in [(2, "USB"), (0, "the Mac's own row")] {
        for streaming in [true, false] {
            let start: Scene = streaming ? [(.start, 0, 0, 2)] : []
            let levels: Scene = [(.macVolume, 0, 0.5, 0.5), (.master, 0, 0.5, 0.5), (.row, speaker, 1, 0.5)]
            let first = levels + start, on: Scene = [(.on, speaker, 0, 4)]
            // A plug with nothing unplugged does nothing.
            let nothing: Scene = [(.plug, 0, 1, 4)]
            var seed: UInt64 = 1, comesUp = 0.0
            while seed < 50 {
                let alone = played(first + on, seed)
                comesUp = (alone.comesUpAt ?? 0) - (alone.stepAt.last ?? 0)
                if comesUp >= 0.12 { break }
                seed += 1
            }
            for key in [Step.Act.keyUp, .keyDown] {
                let press: Scene = [(key, 0, 0, 4)]
                var moved: [String] = []
                for number in -5...25 {
                    let on: Scene = [(.on, speaker, 0, comesUp + Double(number) * 0.02)]
                    let without = played(first + on + nothing, seed), with = played(first + on + press, seed)
                    let at = String(format: "%+.2f s", (with.stepAt.last ?? 0) - (with.comesUpAt ?? 0))
                    guard comesUp >= 0.12, with.stood.count == 2, without.stood.count == 2 else {
                        reds.append("the test itself: the scene didn't play")
                        continue
                    }
                    let volume = zip(with.stood, without.stood).contains { abs($0.volume - $1.volume) > Walk.near }
                    let master = zip(with.stood, without.stood).contains { abs($0.master - $1.master) > 1e-6 }
                    moved.append(at + (volume && master ? " both" : volume ? " Mac" : master ? " Master" : " NOTHING"))
                    let what = "\(key.rawValue) \(at) from the first sound of \(name)" + (streaming ? ", AudioSync already on" : "")
                    if master != with.streamedAtKey || volume == with.streamedAtKey {
                        reds.append(what + (volume ? " moves the Mac's volume" : " doesn't move the Mac's volume") + (master ? " and Master" : ", not Master")
                            + (with.streamedAtKey ? " while AudioSync streams" : " while it doesn't stream"))
                    }
                    let step = key == .keyDown ? 1 : volume ? pow(10, 64 * 0.0625 / 20) : master ? pow(53.0 / 50, 3) : 1
                    for (uid, loud) in with.loudest where loud > (without.loudest[uid] ?? 0) * step * 1.01 + 1e-9 {
                        reds.append(what + ": \(uid) \(dB(loud / (without.loudest[uid] ?? 0))) its level without the key")
                    }
                }
                print("  \(key.rawValue) around the first sound of \(name)\(streaming ? ", AudioSync already on" : ""): " + moved.joined(separator: ", "))
            }
        }
    }
    return reds
}

func scene(_ steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)], _ seed: UInt64) -> Walk {
    var order = Order(seed: seed), dice = Dice(seed)
    order.steps = steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
    return Walk(order)
}

/// An output at 0.1 that AudioSync played on at 0.8 before is chosen in macOS and plays there right after, by its row or by
/// Start: the Mac's own sound never plays there over 0.1, and nothing is louder than 0.9.4. Returns what is red.
func outputChosenAndPlayed() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let choices: [(name: String, uid: String, chosen: Int, other: Int)] = [
        ("the Mac's own speakers chosen", "built-in", 0, 2), ("the USB speaker chosen", "usb", 1, 0),
        ("the Multi-Output Device chosen, the USB speaker on it", "usb", 4, 2),
        ("the Multi-Output Device chosen, the Mac's own speakers on it", "built-in", 4, 2),
    ]
    for choice in choices {
        let usb = choice.uid == "usb"
        let speaker = usb ? 2 : 0, volume = usb ? 1 : 0
        let levels: Scene = [(.defaultOutput, choice.other, 0, 0.5), (.row, speaker, 1, 0), (.zone, volume, 1, 0), (.master, 0, 0.5, 0.5)]
        let played: Scene = [(.macVolume, volume, 0.1, 0.5), (.on, speaker, 0, 3.5), (.macVolume, volume, 0.8, 1), (.stop, 0, 0, 4)]
        let off: Scene = [(.off, speaker, 0, 1)], start: Scene = [(.start, 0, 0, 1.5)]
        let ways: [(name: String, first: Scene, last: Step.Act)] = [
            ("its row switched on while the Mac plays on", levels + played + off + start, .on),
            ("its row switched on with nothing playing", levels + played + off, .on),
            ("its row already on, then Start", levels + played, .start),
        ]
        for way in ways {
            for late in [0, 0.02, 0.05, 0.1, 0.3, 0.5] {
                var line = "", worst = -1.0, loudestOver = 0.0
                for gap in [0, 0.02, 0.1, 0.25, 0.4] {
                    for seed in 1...5 {
                        let last: Scene = [(.defaultOutput, choice.chosen, 1 + late, gap), (way.last, speaker, 0, 4)]
                        let new = scene(way.first + last, UInt64(seed))
                        new.watched = way.first.count
                        new.watchedOutput = choice.uid
                        walk = new
                        let what = "\(choice.name), \(way.name)"
                        for red in judged(new) { reds.append("\(what): \(red.title)") }
                        guard let first = new.heard.first, abs(first.volume - 0.1) < Walk.near else {
                            reds.append("the test itself: \(what) doesn't start at 0.1")
                            continue
                        }
                        var over = 0.0, highest = first.volume
                        for (index, now) in new.heard.enumerated() where now.mac > first.mac * 1.001 && now.mac > Mac.loudness(at: 0.1) * 1.001 {
                            over += (index + 1 < new.heard.count ? new.heard[index + 1].at : mac.clock.now) - now.at
                            highest = max(highest, now.volume)
                        }
                        let then = new.heard.map(\.in094).max() ?? 0
                        let ours = new.heard.map { max($0.mac, $0.ours) }.max() ?? 0
                        let louder = 20 * log10(ours / max(then, Mac.loudness(at: 0.1)))
                        loudestOver = max(loudestOver, louder)
                        let score = over * 1000 + max(0, louder)
                        guard score > worst else { continue }
                        worst = score
                        let written = new.heard.map(\.volume).max() ?? 0
                        line = String(format: "from %.2f to %.2f; the Mac's own sound over 0.10 for %.3f s, at %.2f at most (played %.2f s after, seed %d); ",
                                      first.volume, written, over, highest, gap, seed)
                            + String(format: "0.9.4 plays at %.1f dB at most, this at %.1f", 20 * log10(max(then, 1e-9)), 20 * log10(max(ours, 1e-9)))
                    }
                }
                print("  \(choice.name), told \(late) s later, \(way.name): " + line)
                if worst >= 0.1 { reds.append("\(choice.name), \(way.name), told \(late) s later: \(line)") }
            }
        }
    }
    return reds
}

/// The update he gets: a file 0.9.4 wrote, two zones at 40 and 15 with a local, an AirPlay and a Cast speaker, rows at 60 and
/// 80, Master 55 and old presets. Opened, started, quit and opened again every speaker plays as in 0.9.4, and the file keeps
/// its rows, zones and presets. There is one Cast speaker here, so it is in one zone and then in the other.
func updateFrom094() -> [String] {
    var reds: [String] = []
    let kitchen = "ap:native:kitchen", hall = "ap:native:hall", den = "cc:" + Walk.cast
    func same(_ a: [KeptZone], _ b: [SpeakerZone]) -> Bool {
        a.map(\.id) == b.map(\.id) && a.map(\.members) == b.map(\.members) && a.map(\.volume) == b.map(\.volume)
    }
    for denFirst in [true, false] {
        // A network row shows the level its speaker has; 0.9.4 stores that over the zone's volume, so 60 in a zone at 40 is 150.
        for shown in [false, true] {
            let first = ["lc:built-in", kitchen] + (denFirst ? [den] : []), second = ["lc:usb", hall] + (denFirst ? [] : [den])
            let zones = [KeptZone(id: "z1", members: first, volume: 40), KeptZone(id: "z2", members: second, volume: 15)]
            func stored(_ key: String, _ row: Double, _ zone: Double?) -> Double {
                shown && !key.hasPrefix("lc:") ? row * 100 / (zone ?? 100) : row
            }
            func member(_ key: String, _ row: Double, _ zone: Double?) -> KeptPreset.Member {
                let volume = stored(key, row, zone)
                return KeptPreset.Member(key: key, own: volume, before: volume)
            }
            let lower: [String: Double] = ["z1": 30, "z2": 20]
            func now(_ key: String) -> Double { first.contains(key) ? 40 : 15 }
            func then(_ key: String) -> Double { first.contains(key) ? 30 : 20 }
            let presets: [KeptPreset] = [
                KeptPreset(id: "every speaker in its zone", members: [member("lc:built-in", 50, 30), member(kitchen, 25, 30),
                                                                      member("lc:usb", 90, 20), member(hall, 12, 20), member(den, 18, then(den))],
                           zones: lower, master: 45),
                KeptPreset(id: "two before they joined", members: [member(kitchen, 35, nil), member(hall, 45, nil)], zones: [:], master: 60),
                KeptPreset(id: "two before they joined, others in the zones", members: [
                    member("lc:built-in", 50, 30), member(kitchen, 35, nil), member("lc:usb", 90, 20), member(hall, 45, nil),
                ], zones: lower, master: 60),
                // From here on a speaker has left a zone since, which 0.9.4 forgets.
                KeptPreset(id: "in a zone deleted since", members: [member(kitchen, 40, 50), member("lc:usb", 70, 50)], zones: ["gone": 50], master: 60),
                KeptPreset(id: "in a zone deleted since, in none now", members: [member("lc:bluetooth", 70, 50)], zones: ["gone": 50], master: 60),
                KeptPreset(id: "in the other zone then", members: [member(hall, 25, 30), member("lc:built-in", 50, 30)], zones: ["z1": 30], master: 60),
            ]
            var rows: [String: Double] = ["lc:built-in": 60, "lc:usb": 80, "lc:bluetooth": 90]
            rows[kitchen] = stored(kitchen, shown ? 30 : 80, 40)
            rows[hall] = stored(hall, shown ? 12 : 60, 15)
            rows[den] = stored(den, shown ? 10 : 60, now(den))
            let opening = Opening(rows: rows, zones: zones, presets: presets, master: 55)
            let file = "the Cast speaker in zone \(denFirst ? 1 : 2), network rows \(shown ? "stored over their zone" : "at 60 and 80")"
            for chosen in -1..<presets.count {
                let name = chosen < 0 ? "opened" : "preset \"\(presets[chosen].id)\""
                var steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [(.start, 0, 0, 6)]
                if chosen >= 0 { steps.append((act: .preset, pick: chosen, value: 0, gap: 6)) }
                let again: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
                    (.quit, 0, 0, 1), (.launch, 0, 0, 2), (.start, 0, 0, 6), (.quit, 0, 0, 1),
                ]
                steps += again
                let new = scene(steps, 7)
                new.opening = opening
                walk = new
                let expected = chosen < 0 ? opening : opening.choosing(presets[chosen])
                let on = chosen < 0 ? Set(rows.keys).subtracting(["lc:bluetooth"]) : Set(presets[chosen].members.map(\.key))
                func compare(_ when: String) {
                    guard let app else { return reds.append("the test itself: AudioSync isn't open, \(name)") }
                    var heard: [String: Double] = [:]
                    for (uid, renderer) in app.engine.renderers { heard["lc:" + uid] = 20 * log10(renderer.gain) }
                    for (id, level) in app.nativeAirPlay?.level ?? [:] {
                        heard["ap:native:" + id] = 20 * log10(gain(level) * gain(app.nativeAirPlay?.master ?? 0))
                    }
                    if let cast = app.castSender, cast.live { heard[den] = 20 * log10(gain(new.castLevel * 100) * gain(cast.master)) }
                    if Set(heard.keys) != on { reds.append("\(file), \(name), \(when): \(heard.keys.sorted()) play, \(on.sorted()) in 0.9.4") }
                    var line: [String] = []
                    for (key, level) in heard.sorted(by: { $0.key < $1.key }) {
                        let was = expected.loudness(key)
                        line.append(String(format: "%@ %.2f (%.2f)", key, level, was))
                        // The volume of a zone deleted since goes into the row (S518): 18.1 dB quieter at 50.
                        let deleted = chosen == 3 || chosen == 4 ? 60 * log10(0.5) : 0
                        if !(abs(level - was - deleted) < 0.1) {
                            reds.append(String(format: "%@, %@, %@: %@ at %.2f dB, %.2f in 0.9.4", file, name, when, key, level, was))
                        }
                    }
                    for uid in ["built-in", "usb"] {
                        let output = mac.output(uid), was = new.before.level[uid + "/0"] ?? -1
                        if abs((output?.position ?? 0) - was) > Walk.near {
                            reds.append("\(file), \(name), \(when): \(uid) at volume \(output?.position ?? 0), \(was) in 0.9.4")
                        }
                    }
                    print("  \(file), \(name), \(when), dB (0.9.4's): " + line.joined(separator: ", "))
                }
                func compareFile(_ when: String) {
                    let keptZones = AppSettings.decodeZones(new.values[AppSettings.Keys.zones] as? Data)
                    let keptPresets = AppSettings.decodePresets(new.values[AppSettings.Keys.presets] as? Data)
                    if !same(expected.zones, keptZones) { reds.append("\(file), \(name), \(when): the file's zones changed to \(keptZones)") }
                    if chosen < 3, keptPresets.count != presets.count { reds.append("\(file), \(name), \(when): a preset is lost") }
                    for preset in keptPresets {
                        guard let index = presets.firstIndex(where: { $0.id == preset.id }) else { continue }
                        let was = presets[index]
                        let rowsNow = preset.members.map(\.volume), zonesNow = preset.zones.map(\.volume)
                        let zonesWere = was.zones.sorted { $0.key < $1.key }.map(\.value)
                        guard rowsNow != was.members.map(\.own) || zonesNow != zonesWere || preset.master != was.master else { continue }
                        if index < 3 {
                            reds.append("\(file), \(name), \(when): the file's preset \"\(preset.id)\" changed")
                        } else if chosen < 0 {
                            print("  \(file), \(when): the file's preset \"\(preset.id)\" has rows \(rowsNow.map { $0 ?? -1 }), \(was.members.map { $0.own ?? -1 }) before")
                        }
                    }
                    guard chosen < 3 else { return }
                    let local = new.values[AppSettings.Keys.localVolumes] as? [String: Double] ?? [:]
                    let network = new.values[AppSettings.Keys.airplayVolumes] as? [String: Double] ?? [:]
                    var kept: [String: Double] = [:]
                    for (uid, volume) in local { kept["lc:" + uid] = volume }
                    for (id, volume) in network { kept["ap:" + id] = volume }
                    for (key, volume) in expected.rows where key != den && abs((kept[key] ?? -1) - volume) > 1e-9 {
                        reds.append("\(file), \(name), \(when): the file's row of \(key) is \(kept[key] ?? -1), \(volume) in 0.9.4")
                    }
                    if new.values[AppSettings.Keys.master] as? Double != expected.master {
                        reds.append("\(file), \(name), \(when): the file's Master isn't \(expected.master)")
                    }
                }
                let quit = steps.count - 4
                new.looked = { index in
                    if index == quit - 1 { compare("started") }
                    if index == quit { compareFile("after the first quit") }
                    if index == quit + 2 { compare("opened again") }
                    if index == quit + 3 { compareFile("after the second quit") }
                }
                for red in judged(new) where chosen < 3 { reds.append("\(file), \(name): \(red.title), \(red.detail)") }
            }
        }
    }
    return reds
}

/// The USB speaker at 0.13, Stop, 0.945 set in the fade or 1 s after Stop, then another level while AudioSync plays there and
/// Stop: prints where both versions leave it after each step. Returns what is red.
func setAroundStop() -> [String] {
    var reds: [String] = []
    for (delay, name) in [(0.0, "in the fade"), (1.0, "1.0 s after Stop")] {
        for session in [0.92, 0.1] {
            let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
                (.macVolume, 1, 0.13, 1), (.on, 2, 0, 5), (.stop, 0, 0, delay), (.macVolume, 1, 0.945, 6), (.start, 0, 0, 4),
                (.macVolume, 1, session, 5), (.stop, 0, 0, 5),
            ]
            let new = scene(steps, 292)
            walk = new
            var stands: [String] = []
            new.looked = { index in
                let now = mac.output("usb")?.position ?? -1, then = new.before.level["usb/0"] ?? -1
                stands.append(String(format: "\(steps[index].act.rawValue) %.3f (%.3f)", now, then))
                if abs(now - then) > Walk.near { reds.append("0.945 set \(name), \(session) while it plays: \(now), \(then) in 0.9.4") }
            }
            let what = "0.945 set \(name), \(session) while it plays"
            for red in judged(new) { reds.append("\(what): \(red.title), \(red.detail)") }
            for (version, level) in [("0.9.5", mac.output("usb")?.position ?? -1), ("0.9.4", new.before.level["usb/0"] ?? -1)]
            where abs(level - (delay == 0 ? 0.13 : 0.95)) > Walk.near {
                reds.append("\(what): \(version) ends at \(level)")
            }
            print("  \(what), the USB speaker's volume after each step (0.9.4's): " + stands.joined(separator: ", "))
        }
    }
    return reds
}

/// The USB speaker at 0.84, played, 0.17 set, Stop, and AudioSync killed 1.0 s or 0.22 s after it, then opened again: both
/// versions leave it at 0.84, after the kill at 0.22 s once opened again. Returns what is red.
func killedAfterStop() -> [String] {
    var reds: [String] = []
    for delay in [1.0, 0.22] {
        var ends: [String: Int] = [:], early = 0
        for seed in 1...20 {
            let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
                (.macVolume, 1, 0.84, 1), (.on, 2, 0, 4), (.macVolume, 1, 0.17, 3.3), (.stop, 0, 0, delay), (.kill, 0, 0, 3.4), (.launch, 0, 0, 3.4),
            ]
            let new = scene(steps, UInt64(seed))
            walk = new
            let what = "killed \(delay) s after Stop"
            new.looked = { index in
                guard index >= 4 else { return }
                let now = mac.output("usb")?.position ?? -1, then = new.before.level["usb/0"] ?? -1
                let moment = index == 4 ? "after the kill" : "opened again"
                ends[String(format: "\(moment) %.2f (%.2f)", now, then), default: 0] += 1
                if index == 4, abs(now - 0.84) < Walk.near, abs(then - 0.17) < Walk.near { early += 1 }
                if index == 5 || delay == 1, abs(now - 0.84) > Walk.near || abs(then - 0.84) > Walk.near {
                    reds.append(String(format: "\(what), \(moment): %.2f, %.2f in 0.9.4", now, then))
                }
            }
            for red in judged(new) { reds.append("\(what): \(red.title), \(red.detail)") }
        }
        if early > 0 { reds.append("\(delay) s after Stop, its louder volume is back before 0.9.4's in \(early) of 20") }
        print("  killed \(delay) s after Stop, the USB speaker's volume (0.9.4's), in how many of 20: "
            + ends.sorted { $0.key < $1.key }.map { "\($0.key) in \($0.value)" }.joined(separator: ", "))
    }
    return reds
}

/// The USB speaker set while it plays, then away or present as AudioSync leaves it, with its own volume from before above or
/// below the one set, one set to 0 and one muted. Red where it is louder than in 0.9.4, and quieter too once it was away.
func putBackAfterASet(_ traced: Bool = false) -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let unplug: Scene = [(.unplug, 2, 0, 2)], plug: Scene = [(.plug, 0, 1, 6)], stop: Scene = [(.stop, 0, 0, 4)], start: Scene = [(.start, 0, 0, 4)]
    let kill: Scene = [(.kill, 0, 0, 4)], quit: Scene = [(.quit, 0, 0, 4)], launch: Scene = [(.launch, 0, 0, 4)], mute: Scene = [(.macMute, 1, 0, 1)]
    let preset: Scene = [(.preset, 0, 0, 3)], off: Scene = [(.off, 2, 0, 3)]
    let ways: [(name: String, steps: Scene)] = [
        ("away at a preset without it", unplug + preset + plug), ("away at its switch-off", unplug + off + plug), ("away at a Stop", unplug + stop + plug),
        ("away at a quit", unplug + quit + plug + launch), ("away at a Stop and the next Start", unplug + stop + start + plug + stop),
        ("back with its row on, then Stop", unplug + plug + stop), ("present at a Stop", stop), ("present at its switch-off", off),
        ("present at a kill", kill + launch), ("away at a kill", unplug + kill + plug + launch),
    ]
    let levels: [(found: Double, his: Double, muted: Bool)] = [(0.7, 0.3, false), (0.3, 0.7, false), (0.7, 0, false), (0.7, 0.3, true)]
    for way in ways {
        for level in levels {
            let first: Scene = [(.macVolume, 1, level.found, 1), (.on, 0, 0, 4), (.savePreset, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, level.his, 2)]
            let next: Scene = [(.start, 0, 0, 1), (.on, 2, 0, 4), (.stop, 0, 0, 4)]
            var seed: UInt64 = 1, new = scene(first, 1)
            // One whose settings hold no other preset, and the USB speaker off.
            while seed < 60 {
                new = scene(first, seed)
                walk = new
                _ = new.run()
                if new.presets.count == 1, !new.presets[0].members.contains(where: { $0.key == "lc:usb" }) { break }
                seed += 1
            }
            let steps = first + (level.muted ? mute : []) + way.steps + next
            new = scene(steps, seed)
            new.traced = traced
            walk = new
            let what = String(format: "\(way.name), USB from %.2f, set to %.2f", level.found, level.his) + (level.muted ? " and muted" : "")
            if traced { print("  TRACE: " + what) }
            var line: [String] = []
            new.looked = { index in
                guard index > 2 else { return }
                let now = mac.output("usb")?.position ?? -1, then = new.before.level["usb/0"] ?? -1, after = steps[index].act.rawValue
                let muted = mac.output("usb")?.muted == true, row = app?.enabledLocal.contains("usb") == true
                line.append(String(format: "\(after) %.2f (%.2f)", now, then) + (muted ? " muted" : "") + (row ? " on" : ""))
                if now > then + Walk.near || new.goesAway && now < then - Walk.near { reds.append(String(format: "\(what): %.2f after \(after), %.2f in 0.9.4", now, then)) }
            }
            let own = judged(new)
            if seed == 60 { reds.append("the test itself: no settings without another preset") }
            print("  \(what) (0.9.4's): " + line.joined(separator: ", "))
            for red in own { print("    a random order would say: \(red.title), \(red.detail)") }
        }
    }
    return reds
}

/// The check against 0.9.4 finds a volume put in by hand: one older than the one set last, and one 10 dB louder than it, on an
/// output never away and on one that was. Returns what is red.
func wrongLevelIsFound() -> [String] {
    var reds: [String] = []
    for (level, what) in [(0.8, "an older volume"), (0.3 + 10.0 / 64, "a volume 10 dB too loud")] {
        for away in [false, true] {
            // A plug with nothing unplugged does nothing.
            let steps: [(act: Step.Act, pick: Int, value: Double, gap: Double)] = [
                (.macVolume, 1, 0.8, 1), (.on, 2, 0, 4), (.macVolume, 1, 0.3, 1), (away ? .unplug : .plug, 2, 1, 1), (.plug, 0, 1, 4),
                (.plug, 0, 1, 4),
            ]
            let new = scene(steps, 1)
            walk = new
            new.looked = { index in
                guard index == 4, let usb = mac.index(of: "usb") else { return }
                mac.outputs[usb].level[0] = level
            }
            let found = judged(new).filter { $0.rule == "D" }, name = what + (away ? " on an output that was away" : "")
            print("  \(name), put in by hand: " + (found.first.map { "\($0.title), \($0.detail)" } ?? "NOT FOUND"))
            if found.isEmpty { reds.append("the test itself: \(name), put in by hand, isn't found") }
        }
    }
    return reds
}

/// A volume key 0.5 s and 0.1 s before Start, or before a row is switched on: it moves the default output's own volume one step
/// in both versions, nothing on a Multi-Output Device, never Master, and nothing plays louder than in 0.9.4. Returns what is red.
func keyBeforeStart() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let defaults: [(name: String, pick: Int, uid: String?)] = [("the Mac's own speakers", 0, "built-in"), ("the USB speaker", 1, "usb"),
                                                               ("the Multi-Output Device", 4, nil)]
    for output in defaults {
        for (speaker, uid) in [(0, "built-in"), (2, "usb")] {
            let levels: Scene = [(.defaultOutput, output.pick, 0, 0.5), (.macVolume, 0, 0.5, 0), (.macVolume, 1, 0.5, 0),
                                 (.master, 0, 0.5, 0), (.row, speaker, 1, 0.5)]
            let played: Scene = [(.on, speaker, 0, 4), (.stop, 0, 0, 4)]
            let ways: [(name: String, first: Scene, last: Step.Act)] = [
                ("Start with its row on", levels + played, .start), ("its row switched on", levels, .on), ("Start with nothing on", levels, .start),
            ]
            for way in ways {
                for key in [Step.Act.keyUp, .keyDown] {
                    var line: [String] = []
                    for ahead in [0.5, 0.1] {
                        let pressed = way.first.count
                        let last: Scene = [(key, 0, 0, ahead), (way.last, speaker, 0, 4), (.stop, 0, 0, 4)]
                        let new = scene(way.first + last, 11)
                        (new.watched, new.watchedOutput) = (pressed, uid)
                        walk = new
                        let what = "\(key.rawValue) \(ahead) s before \(way.name) (\(uid)), \(output.name) chosen"
                        let step = key == .keyUp ? 0.0625 : -0.0625
                        var stands: [String] = []
                        new.looked = { index in
                            guard index >= pressed else { return }
                            for port in ["built-in", "usb"] {
                                let now = mac.output(port)?.position ?? -1, then = new.before.level[port + "/0"] ?? -1
                                if port == output.uid ?? uid { stands.append(String(format: "%.4f (%.4f)", now, then)) }
                                if abs(now - then) > Walk.near { reds.append("\(what): \(port) at \(now), \(then) in 0.9.4, after step \(index - pressed)") }
                                let expected = port == output.uid ? 0.5 + step : 0.5
                                if index == pressed, abs(now - expected) > Walk.near { reds.append("\(what): \(port) at \(now), not \(expected)") }
                            }
                            for master in [app?.masterVolume ?? -1, new.before.master] where abs(master - 50) > 1e-6 {
                                reds.append("\(what): Master at \(master), not 50")
                            }
                        }
                        for red in judged(new) { reds.append("\(what): \(red.title), \(red.detail)") }
                        let ours = new.heard.map { max($0.mac, $0.ours) }.max() ?? 0, then = new.heard.map(\.in094).max() ?? 0
                        if ours > then * 1.01 + 1e-9 { reds.append("\(what): \(uid) \(dB(ours / then)) 0.9.4") }
                        line.append("\(ahead) s\(then > 0 ? "" : ", nothing heard"): " + stands.joined(separator: ", "))
                    }
                    print("  \(key.rawValue) before \(way.name) (\(uid)), \(output.name) chosen, volume after the key, that and Stop (0.9.4's): "
                        + line.joined(separator: "; "))
                }
            }
        }
    }
    return reds
}

/// Plays the named steps of the random order `seed` and prints both versions after each change.
/// The steps `wanted` of random order `seed`.
func cut(_ seed: UInt64, _ wanted: [(act: Step.Act, pick: Int)]) -> Order {
    var order = Order(seed: seed), next = 0
    let all = order.steps
    order.steps = []
    for step in all where next < wanted.count && step.act == wanted[next].act && step.pick == wanted[next].pick {
        order.steps.append(step)
        next += 1
    }
    return order
}
/// Plays `order` again and prints every change.
func show(_ order: Order) {
    let new = Walk(order)
    new.traced = true
    walk = new
    _ = new.run()
}
func trace(_ seed: UInt64, _ wanted: [(act: Step.Act, pick: Int)], keyAfter: Double? = nil) {
    var order = cut(seed, wanted)
    let next = order.steps.count
    if let keyAfter {
        for index in order.steps.indices.dropLast() where order.steps[index].act == .stop && [.keyUp, .keyDown, .jack].contains(order.steps[index + 1].act) {
            order.steps[index].gap = keyAfter
        }
    }
    print("  TRACE of seed \(seed), \(next) of \(wanted.count) steps" + (keyAfter.map { ", the act after Stop \($0) s after it" } ?? ""))
    let new = Walk(order)
    new.traced = true
    walk = new
    for red in judged(new) { print("    red: \(red.title), \(red.detail)") }
    for name in new.allowances { print("    allowed: \(name)") }
}

/// Orders that once ended louder than 0.9.4: an older volume of its own over a lower one on an output that was away, and the
/// keys pressed right after Stop. Returns what is red.
func onceLouder() -> [String] {
    let orders: [(seed: UInt64, steps: [(act: Step.Act, pick: Int)])] = [
        (24540, [(.preset, 938), (.macVolume, 248), (.jack, 698), (.stop, 442), (.keyUp, 894), (.keyDown, 312), (.leave, 259), (.on, 977)]),
        (24594, [(.jack, 107), (.on, 428), (.preset, 368), (.jack, 335), (.jack, 233), (.stop, 704), (.keyDown, 889), (.preset, 474), (.leave, 233)]),
        (24594, [(.jack, 107), (.on, 428), (.preset, 368), (.mute, 220), (.jack, 335), (.jack, 233), (.mute, 352), (.stop, 704), (.keyDown, 889), (.on, 847)]),
        (24594, [(.jack, 107), (.on, 428), (.preset, 368), (.jack, 335), (.jack, 233), (.stop, 704), (.keyDown, 889), (.on, 847)]),
        (7979, [(.on, 531), (.macVolume, 914), (.unplug, 951), (.plug, 597), (.preset, 423), (.stop, 211), (.macVolume, 142)]),
        (8169, [(.plugElsewhere, 337), (.on, 256), (.preset, 529), (.macVolume, 341), (.unplug, 863), (.preset, 300), (.plug, 935), (.row, 189)]),
        (18720, [(.on, 422), (.savePreset, 678), (.preset, 204), (.macVolume, 221), (.unplug, 569), (.preset, 448), (.preset, 444), (.plug, 432)]),
        (13321, [(.preset, 394), (.stop, 900), (.start, 830), (.unplug, 987), (.networkBack, 578), (.plug, 348), (.master, 974), (.macVolume, 674),
                 (.stop, 441), (.kill, 741)]),
        (17001, [(.on, 38), (.jack, 240), (.preset, 2), (.macVolume, 195), (.kill, 378), (.on, 20), (.row, 250), (.stop, 919), (.jack, 227)]),
        (22833, [(.on, 960), (.plug, 268), (.stop, 12), (.macVolume, 383), (.on, 957), (.macVolume, 876), (.stop, 679), (.keyUp, 309), (.networkBack, 965)]),
        (7898, [(.start, 84), (.plug, 16), (.unplug, 479), (.on, 170), (.plug, 643), (.macVolume, 1), (.stop, 606)]),
        (783, [(.preset, 87), (.on, 684), (.macVolume, 898), (.stop, 189), (.unplug, 156), (.plug, 37)]),
    ]
    var reds: [String] = []
    for (seed, steps) in orders {
        let order = cut(seed, steps)
        let new = Walk(order)
        walk = new
        var line: [String] = []
        new.looked = { index in
            let now = mac.outputs.filter { $0.hasVolume && new.ports[$0.port]?.wentAway == true }
            guard !now.isEmpty, order.steps.indices.contains(index) else { return }
            line.append(order.steps[index].act.rawValue)
            for output in now {
                line.append(String(format: "\(output.uid)\(output.listed ? "" : " away") %.2f (%.2f)", output.position, new.before.level[output.port] ?? -1))
            }
        }
        let found = judged(new)
        if order.steps.count != steps.count { reds.append("the test itself: seed \(seed) has other steps") }
        print("  seed \(seed), \(steps.count) steps: " + (found.isEmpty ? "green" : "\(found.count) red"))
        if !line.isEmpty { print("    0.9.4's in brackets: " + line.joined(separator: " ")) }
        for port in new.bothWays.keys.sorted() { print(new.inBoth(port)) }
        for name in new.allowances { print("    allowed: \(name)") }
        for red in found { reds.append("seed \(seed): \(red.title), \(red.detail)") }
        if found.contains(where: { $0.rule == "D" }) { show(order) }
    }
    return reds
}

/// The orders behind differences from 0.9.4 that are gone: the volume keys right after Stop, an unplug right after Stop, and a
/// volume set after an unplug, a quit or a kill and a launch without the output. Returns what is red.
func orderedBefore() -> [String] {
    var reds: [String] = []
    let orders: [(name: String, order: Order, steps: Int)] = [
        ("seed 1804", cut(1804, [(.jack, 454), (.start, 239), (.on, 289), (.macVolume, 199), (.stop, 63), (.keyDown, 830), (.off, 741),
                                 (.defaultOutput, 128), (.keyDown, 92)]), 9),
        ("seed 4672", cut(4672, [(.preset, 322), (.defaultOutput, 231), (.stop, 25), (.keyUp, 729), (.keyUp, 934), (.keyDown, 149), (.on, 620),
                                 (.keyUp, 874)]), 8),
        ("seed 783", cut(783, [(.preset, 87), (.on, 684), (.macVolume, 898), (.stop, 189), (.unplug, 156), (.plug, 37)]), 6),
        ("seed 2029", cut(2029, [(.on, 967), (.on, 755), (.unplug, 147), (.quit, 133), (.master, 672), (.plug, 122), (.macVolume, 282), (.preset, 819),
                                 (.master, 34), (.kill, 910), (.zone, 820)]), 11),
        ("unplugged while it plays, then a quit", Order.unpluggedAndQuit(10), 10),
        ("unplugged while it plays, then a kill", Order.unpluggedAndQuit(5), 10),
    ]
    for (name, order, steps) in orders {
        if order.steps.count != steps { reds.append("the test itself: \(name) has other steps") }
        print("  TRACE: " + name)
        let new = Walk(order)
        new.traced = true
        walk = new
        new.looked = { index in
            guard order.steps.indices.contains(index) else { return }
            var line: [String] = []
            for output in mac.outputs where output.hasVolume {
                let then = new.before.level[output.port] ?? -1
                line.append(String(format: "\(output.uid)\(output.listed ? "" : " away") %.4f (%.4f)", output.position, then))
            }
            print("  \(name), after \(order.steps[index].act.rawValue) (0.9.4's): " + line.joined(separator: ", "))
        }
        for red in judged(new) { reds.append("\(name): \(red.title), \(red.detail)") }
        for name in new.allowances { print("    allowed: \(name)") }
    }
    return reds
}

/// The USB speaker set from `own` to `his` while AudioSync plays there, then a Stop and a Start `gap` s later, traced: a
/// louder one goes back only as 0.9.4 does it, never before a Start. Returns what is red.
func startRightAfterStop() -> [String] {
    var reds: [String] = []
    for (own, his, gap) in [(0.83, 0.4, 0.08), (0.83, 0.4, 0.45), (0.83, 0.4, 1.0), (0.4, 0.83, 0.08), (0.4, 0.83, 0.45)] {
        let new = scene([(.macVolume, 1, own, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, his, 2), (.stop, 0, 0, gap),
                         (.start, 0, 0, 4), (.stop, 0, 0, 4)], 1)
        let what = (own == 0.83 && gap < 0.6 ? "seed 15352: " : "")
            + String(format: "USB from %.2f, set to %.2f, a Start %.2f s after the Stop", own, his, gap)
        print("  TRACE: " + what)
        new.traced = true
        walk = new
        let found = judged(new)
        for red in found { reds.append("\(what): \(red.title), \(red.detail)") }
        for name in new.allowances { print("    allowed: \(name)") }
        if own > his, new.isApart { reds.append("\(what): not as in 0.9.4 on the same order") }
        print("  \(what): " + (found.isEmpty ? "green" : "\(found.count) red"))
    }
    return reds
}

/// The USB speaker, chosen in macOS, at 0.30, played at 0.83, and a Stop: it is down before the Mac's own sound returns, where
/// 0.9.4 still plays that at 0.83, and both leave it at 0.30. Returns what is red.
func lowerBeforeTheOwnSound() -> [String] {
    var reds: [String] = []
    for seed in 1...20 {
        let new = scene([(.macVolume, 1, 0.3, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.83, 2), (.stop, 0, 0, 4)], UInt64(seed))
        walk = new
        let found = judged(new), returns = new.asItReturns["usb/0"], end = mac.output("usb")?.position ?? -1, then = new.before.level["usb/0"] ?? -1
        let what = "USB from 0.30, played at 0.83, a Stop, seed \(seed)"
        for red in found { reds.append("\(what): \(red.title), \(red.detail)") }
        if abs((returns?.now ?? -1) - 0.3) > Walk.near || abs((returns?.then ?? -1) - 0.83) > Walk.near {
            reds.append("\(what): the Mac's own sound returns at \(returns?.now ?? -1), \(returns?.then ?? -1) in 0.9.4, not 0.30 and 0.83")
        }
        if abs(end - 0.3) > Walk.near || abs(then - 0.3) > Walk.near { reds.append("\(what): ends at \(end), \(then) in 0.9.4, not 0.30") }
        if seed == 1 {
            print(String(format: "  USB from 0.30, played at 0.83, a Stop (0.9.4's): the Mac's own sound returns at %.2f (%.2f), ends at %.2f (%.2f)",
                         returns?.now ?? -1, returns?.then ?? -1, end, then))
        }
    }
    return reds
}

/// The USB speaker at `own`, set to `his` or not while AudioSync plays there, a Stop, 0.55 set once the fade is over, a Start
/// within 0.6 s of the Stop, 0.2 set and a Stop. An own volume not lower than the one played stays owed as in 0.9.4; a lower
/// one is back by then, and 0.55 is its own now. Returns what is red.
func setBeforeAQuickStart() -> [String] {
    var reds: [String] = []
    for (own, his) in [(0.83, 0.4), (0.4, 0.83), (0.4, 0.4)] {
        let waits = own >= his, what = String(format: "USB from %.2f, %.2f as it stops, 0.55 before a quick Start", own, his)
        let second: Step.Act = his == own ? .plug : .macVolume
        var played = false
        for seed in 1...60 where !played {
            // A plug with nothing unplugged does nothing.
            let new = scene([(.macVolume, 1, own, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 2, 0, 4), (second, 1, his, 2),
                             (.stop, 0, 0, 0.3), (.macVolume, 1, 0.55, 0.02), (.start, 0, 0, 0.2), (.plug, 0, 1, 4), (.macVolume, 1, 0.2, 2),
                             (.stop, 0, 0, 4)], UInt64(seed))
            new.title = what
            walk = new
            var faded = false, line: [String] = [], end = (now: 0.0, then: 0.0), apart = false
            new.looked = { index in
                guard index >= 4 else { return }
                if index == 4 { faded = app?.engine.stopping == nil }
                if index == 6 { played = faded && app?.engine.isRunning == true }
                end = (now: mac.output("usb")?.position ?? -1, then: new.before.level["usb/0"] ?? -1)
                apart = apart || abs(end.now - end.then) > Walk.near
                line.append(String(format: "%.2f (%.2f)", end.now, end.then))
            }
            let found = judged(new)
            guard played else { continue }
            print("  \(what), seed \(seed) (0.9.4's): " + line.joined(separator: ", "))
            for red in found { reds.append("\(what): \(red.title), \(red.detail)") }
            if waits, apart { reds.append("\(what): not as in 0.9.4") }
            for (level, wanted) in [(end.now, waits ? own : 0.55), (end.then, own)] where abs(level - wanted) > Walk.near {
                reds.append("\(what): ends at \(level), not \(wanted)")
            }
        }
        if !played { reds.append("the test itself: \(what): no Start came in time") }
    }
    return reds
}

/// An output AudioSync plays on beside the Mac's own speakers goes away and comes back, in the same port or another, at the volume
/// it left with or one another device left on it, and is set, switched off, stopped or killed around that: as in 0.9.4 at every
/// step, but for the scenes known to stand apart by the let-go at the fade's end. Returns what is red.
func playedAgainAfterAnUnplug() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let usb: Scene = [(.macVolume, 1, 0.5, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4)], elsewhere: Scene = [(.plugElsewhere, 0, 0.66, 1.5)]
    let set: Scene = [(.unplug, 2, 0, 2.4), (.plug, 0, 0.1, 0.08), (.macVolume, 1, 0.68, 4.6), (.off, 2, 0, 6)]
    let headset: Scene = [(.macVolume, 2, 0.5, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4)], back: Scene = [(.plug, 0, 1, 4), (.off, 3, 0, 4)]
    let short: Scene = [(.unplug, 0, 0, 0.3)], long: Scene = [(.unplug, 0, 0, 5)]
    let stopped: Scene = [(.macVolume, 2, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.stop, 0, 0, 4), (.macVolume, 2, 0.5, 1), (.start, 0, 0, 4),
                          (.macVolume, 2, 0.7, 2)]
    let louder: Scene = [(.macVolume, 2, 0.9, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.macVolume, 2, 0.5, 2)]
    let quieter: Scene = [(.macVolume, 2, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.macVolume, 2, 0.7, 2)]
    let quick: Scene = [(.stop, 0, 0, 0.3), (.macVolume, 2, 0.6, 0.02), (.start, 0, 0, 4), (.macVolume, 2, 0.3, 2)]
    let before: Scene = [(.macVolume, 2, 0.09, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.macVolume, 2, 0.8, 2)]
    func pulledAtStop(_ away: Double) -> Scene {
        let last: Scene = [(.stop, 0, 0, 0.07), (.unplug, 0, 0, away), (.plug, 0, 1, 4)]
        return before + last
    }
    let pulledBefore: Scene = [(.unplug, 0, 0, 0.1), (.stop, 0, 0, 0.21), (.plug, 0, 1, 4)]
    func killedAway(_ after: Double) -> Scene {
        let last: Scene = [(.unplug, 0, 0, after), (.kill, 0, 0, 2), (.launch, 0, 0, 2), (.plug, 0, 1, 2), (.macVolume, 2, 0.2, 2), (.start, 0, 0, 4),
                           (.stop, 0, 0, 4)]
        return quieter + last
    }
    let same: Scene = [(.macVolume, 2, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.macVolume, 2, 0.8, 2), (.unplug, 0, 0, 5), (.plug, 0, 1, 4),
                       (.stop, 0, 0, 4)]
    let slid: Scene = [(.macVolume, 2, 0.7, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.stop, 0, 0, 4), (.slider, 2, 0.1, 1), (.unplug, 0, 0, 5),
                       (.plug, 0, 1, 4), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    let ports: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.8, 2), (.plugElsewhere, 0, 0.66, 4),
                        (.plugBack, 0, 0, 4), (.stop, 0, 0, 4)]
    let again: Scene = [(.plug, 0, 1, 5), (.stop, 0, 0, 4)]
    func offAndAway(_ away: Double) -> Scene {
        [(.macVolume, 2, 0.1, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.off, 3, 0, 0.25), (.unplug, 0, 0, away), (.plug, 0, 1, 4), (.on, 3, 0, 4), (.stop, 0, 0, 4)]
    }
    let crashed: Scene = [(.macVolume, 1, 0.9, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.plugElsewhere, 0, 0.3, 4), (.plugBack, 0, 0, 4), (.kill, 0, 0, 2),
                          (.launch, 0, 0, 2), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    func movedTwice(_ after: Double) -> Scene {
        [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.7, 2), (.stop, 0, 0, after), (.macVolume, 1, 0.1, 2),
         (.plugElsewhere, 1, 0, 2), (.plugElsewhere, 1, 0, 2), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    }
    func awayAndBack(_ after: Double) -> Scene {
        [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.7, 2), (.stop, 0, 0, after), (.macVolume, 1, 0.1, 2),
         (.plugElsewhere, 1, 0, 2), (.plugBack, 0, 0, 2), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    }
    func ownSetAgain(_ after: Double, _ start: Double) -> Scene {
        [(.macVolume, 1, 0.1, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.9, 2), (.stop, 0, 0, after), (.macVolume, 1, 0.1, start),
         (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    }
    // Order 4485: AudioSync quits 0.7 s after the Stop, and one key up brings the volume back to the own one.
    let keyThenQuit: Scene = [(.macVolume, 1, 0.5, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 1.5), (.on, 2, 0, 0.7), (.macVolume, 1, 0.7, 0.1),
                              (.stop, 0, 0, 0.25), (.keyDown, 0, 0, 0.45), (.quit, 0, 0, 0.1), (.keyUp, 0, 0, 0.1), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    // Order 48705.
    let backAndKilled: Scene = [(.macVolume, 2, 0.1, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.unplug, 0, 0, 0.1), (.plug, 0, 1, 0.1), (.stop, 0, 0, 0.25),
                                (.kill, 0, 0, 2), (.launch, 0, 0, 4)]
    func oneKey(_ key: Step.Act, _ own: Double, _ his: Double, _ after: Double) -> Scene {
        [(.macVolume, 1, own, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, his, 2), (.stop, 0, 0, after),
         (key, 0, 0, 0.25), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    }
    func equalAtTheStop(_ away: Bool) -> Scene {
        let first: Scene = [(.macVolume, 1, 0.5, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.stop, 0, 0, 0.45), (.macVolume, 1, 0.6, 0.1),
                            (.start, 0, 0, 4), (.macVolume, 1, 0.3, 2)]
        let gone: Scene = [(.unplug, 2, 0, 5), (.plug, 0, 1, 4)], last: Scene = [(.quit, 0, 0, 2)]
        return first + (away ? gone : []) + last
    }
    // Orders 32053 and 14600 of the levels' own random check.
    let presentAgain: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.stop, 0, 0, 0.25), (.macVolume, 1, 0.5, 0.25),
                               (.start, 0, 0, 1.5), (.stop, 0, 0, 0.45), (.macVolume, 1, 0.3, 1.5), (.start, 0, 0, 4), (.stop, 0, 0, 4)]
    let keysAndKill: Scene = [(.macVolume, 1, 0.1, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 1.5), (.on, 2, 0, 0.25), (.macVolume, 1, 0.7, 0.7),
                              (.stop, 0, 0, 0.45), (.keyUp, 0, 0, 0.7), (.start, 0, 0, 1.5), (.stop, 0, 0, 0.25), (.keyDown, 0, 0, 0.45),
                              (.start, 0, 0, 0.25), (.kill, 0, 0, 2), (.launch, 0, 0, 4)]
    let stepLower: Scene = [(.macVolume, 1, 0.5, 0.5), (.defaultOutput, 1, 0, 0.5), (.keyDown, 0, 0, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4),
                            (.macVolume, 1, 0.5, 2), (.stop, 0, 0, 0.45), (.macVolume, 1, 0.6, 0.1), (.start, 0, 0, 4), (.macVolume, 1, 0.3, 2),
                            (.quit, 0, 0, 2)]
    // Orders 2220, 2204, 14490, 95157, 40783 and 48787 of the levels' own random check, at their own times; the app sees an unplug 0.3 s late.
    func order2220(_ pick: Int, _ speaker: Int, _ unplug: Int) -> Scene {
        [(.macVolume, pick, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, speaker, 0, 4), (.stop, 0, 0, 0.1), (.slider, pick, 0.7, 0.1), (.unplug, unplug, 0, 0.1),
         (.start, 0, 0, 0.1), (.plug, 0, 1, 0.1), (.stop, 0, 0, 0.1), (.slider, pick, 0.9, 4)]
    }
    let order14490: Scene = [(.macVolume, 1, 0.3, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.unplug, 2, 0, 0.1),
                             (.stop, 0, 0, 0.1), (.plug, 0, 0.1, 0.1), (.keyUp, 0, 0, 0.1), (.start, 0, 0, 0.1), (.stop, 0, 0, 0.25), (.keyDown, 0, 0, 0.7),
                             (.start, 0, 0, 0.7), (.off, 2, 0, 1.5), (.slider, 1, 0.1, 4)]
    let order95157: Scene = [(.macVolume, 1, 0.1, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.9, 1.5), (.unplug, 2, 0, 0.25),
                             (.stop, 0, 0, 0.1), (.plug, 0, 1, 0.1), (.start, 0, 0, 0.25), (.unplug, 2, 0, 0.25), (.kill, 0, 0, 2), (.launch, 0, 0, 4)]
    let order40783: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.stop, 0, 0, 0.1), (.slider, 1, 0.5, 0.1), (.start, 0, 0, 0.25),
                             (.stop, 0, 0, 0.45), (.start, 0, 0, 0.25), (.stop, 0, 0, 0.45), (.slider, 1, 0.7, 0.1), (.quit, 0, 0, 2), (.launch, 0, 0, 4)]
    let order48787: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 1.5), (.off, 2, 0, 1.5), (.on, 2, 0, 1.5), (.unplug, 2, 0, 0.1),
                             (.plugElsewhere, 0, 0.1, 0.25), (.stop, 0, 0, 1.5), (.macVolume, 1, 0.7, 0.1), (.unplug, 2, 0, 0.45), (.start, 0, 0, 0.1),
                             (.stop, 0, 0, 0.1), (.plugBack, 0, 0, 0.45), (.slider, 1, 0.9, 0.1), (.quit, 0, 0, 2)]
    let secondPortAgain: Scene = [(.launch, 0, 0, 2), (.plugAgain, 0, 0, 4), (.on, 2, 0, 4), (.stop, 0, 0, 4)]
    let order10815: Scene = [(.macVolume, 1, 0.1, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 1.5), (.macVolume, 1, 0.9, 0.45), (.stop, 0, 0, 0.1),
                             (.start, 0, 0, 0.1), (.unplug, 2, 0, 0.45), (.plug, 0, 1, 0.25), (.stop, 0, 0, 0.7), (.slider, 1, 0.7, 4)]
    func order9023(_ pick: Int, _ speaker: Int, _ unplug: Int) -> Scene {
        [(.macVolume, pick, 0.5, 0.5), (.on, 0, 0, 0.5), (.on, speaker, 0, 0.1), (.unplug, unplug, 0, 0.1), (.stop, 0, 0, 0.45), (.start, 0, 0, 0.7),
         (.plug, 0, 1, 1.5), (.unplug, unplug, 0, 0.45), (.plug, 0, 1, 1.5), (.stop, 0, 0, 0.45), (.start, 0, 0, 0.1), (.off, speaker, 0, 0.25),
         (.macVolume, pick, 0.3, 4)]
    }
    let order21420: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 0.7), (.unplug, 2, 0, 0.7), (.plug, 0, 1, 0.25), (.unplug, 2, 0, 0.1),
                             (.plug, 0, 1, 0.1), (.stop, 0, 0, 0.25), (.start, 0, 0, 0.1), (.macVolume, 1, 0.7, 0.1), (.unplug, 2, 0, 0.25),
                             (.plug, 0, 1, 1.5), (.unplug, 2, 0, 0.7), (.plug, 0, 1, 0.25), (.kill, 0, 0, 0.1), (.launch, 0, 0, 4)]
    let order61381: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 0.1), (.off, 2, 0, 0.25), (.macVolume, 1, 0.5, 0.1), (.quit, 0, 0, 0.05),
                             (.launch, 0, 0, 0.05), (.on, 2, 0, 0.25), (.unplug, 2, 0, 0.25), (.plug, 0, 1, 0.45), (.stop, 0, 0, 0.25),
                             (.start, 0, 0, 0.25), (.stop, 0, 0, 0.1), (.macVolume, 1, 0.7, 1.5), (.kill, 0, 0, 0.1), (.launch, 0, 0, 0.6),
                             (.slider, 1, 0.9, 4)]
    let order21273: Scene = [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 0.7), (.unplug, 2, 0, 0.7), (.plugElsewhere, 0, 0.3, 0.25),
                             (.unplug, 2, 0, 0.1), (.plug, 0, 1, 0.1), (.stop, 0, 0, 0.25), (.start, 0, 0, 0.1), (.macVolume, 1, 0.7, 0.1),
                             (.unplug, 2, 0, 0.25), (.plug, 0, 1, 1.5), (.unplug, 2, 0, 0.7), (.plugBack, 0, 0, 0.25), (.kill, 0, 0, 0.1), (.launch, 0, 0, 4)]
    let order51105: Scene = [(.macVolume, 1, 0.1, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 0.1), (.off, 2, 0, 0.7), (.on, 2, 0, 0.7),
                             (.unplug, 2, 0, 0.1), (.plug, 0, 0.1, 0.7), (.stop, 0, 0, 0.1), (.start, 0, 0, 0.25), (.stop, 0, 0, 0.45), (.keyUp, 0, 0, 0.1),
                             (.kill, 0, 0, 0.1), (.launch, 0, 0, 0.15), (.unplug, 2, 0, 1.5), (.plug, 0, 0.1, 0.45), (.keyUp, 0, 0, 4)]
    /// The same with 0.45 s after each of the first two returns: AudioSync looks for a speaker 0.3 s after the Mac lists it.
    func heardOnReturn(_ order: Scene) -> Scene {
        var order = order
        order[4].gap = 0.45
        order[6].gap = 0.45
        return order
    }
    // The volumes those come back at, one per unplug; the last of 21273's goes with the first port.
    let returnsInTurn: [(name: String, levels: [Double])] = [
        ("order 9023 at", [0.1, 0.9]), ("order 9025 at", [0.1, 0.9]), ("order 21420 at", [0.3, 0.5, 0.3, 0.9]), ("order 21273 at", [0.3, 0.5, 0.3]),
        ("order 51105 at", [0.5, 0.9]),
    ]
    func setAndQuit(_ after: Double, _ start: Double) -> Scene {
        [(.macVolume, 1, 0.7, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.stop, 0, 0, after), (.macVolume, 1, 0.9, start), (.start, 0, 0, 4),
         (.macVolume, 1, 0.1, 4), (.quit, 0, 0, 2)]
    }
    func setAfter(_ level: Double) -> Scene { [(.plug, 0, 1, 5), (.macVolume, 2, level, 2), (.stop, 0, 0, 4)] }
    func playedOnce(_ port: Double) -> Scene {
        [(.macVolume, 1, 0.3, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.8, 2), (.off, 2, 0, 4), (.plugElsewhere, 0, port, 2), (.on, 2, 0, 4),
         (.off, 2, 0, 4), (.plugBack, 0, 0, 2), (.on, 2, 0, 4), (.stop, 0, 0, 4)]
    }
    func turnedDown(_ elsewhere: Bool) -> Scene {
        let first: Scene = [(.macVolume, 1, 0.7, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.1, 2)]
        let moved: Scene = [(.plugElsewhere, 0, 0.5, 4), (.plugBack, 0, 0, 4)], gone: Scene = [(.unplug, 2, 0, 5), (.plug, 0, 1, 4)]
        return first + (elsewhere ? moved : gone) + [(.stop, 0, 0, 4)]
    }
    // The desktop's order 14140: its speaker 0 is the USB one here and its AirPlay speaker the kitchen. AudioSync chooses no default output on
    // the Mac, so that step is left out.
    let order14140: Scene = [(.macVolume, 1, 0.93, 0.5), (.on, 2, 0, 1.5), (.on, 5, 0, 1.5), (.unplug, 2, 0, 0.1), (.off, 5, 0, 0.1), (.off, 2, 0, 0.02),
                             (.plug, 0, 1, 0.02), (.macVolume, 1, 0.2, 1.5)]
    func offAndMoved(_ rowMoved: Bool) -> Scene {
        let first: Scene = [(.macVolume, 1, 0.7, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4)], row: Scene = [(.row, 2, 0.6, 0.5)]
        return first + (rowMoved ? row : [])
            + [(.macVolume, 1, 0.3, 2), (.off, 2, 0, 0.2), (.plugElsewhere, 0, 0.5, 2), (.plugBack, 0, 0, 4)]
    }
    // `ends`: where 0.9.4 ends, for the ones it is known for.
    let ways: [(name: String, steps: Scene, returnsAt: Double?, ends: Double?)] = [
        ("USB played at 0.50, unplugged, back in the same port, set to 0.68, switched off", usb + set, nil, nil),
        ("USB played at 0.50, moved to another port at 0.66, unplugged, back in that port, set to 0.68, switched off", usb + elsewhere + set, nil, nil),
        ("headphones played at 0.50, away for 5 s, back at 0.70, switched off", headset + long + back, 0.7, nil),
        ("headphones played at 0.50, away for 5 s, back at 0.30, switched off", headset + long + back, 0.3, nil),
        ("headphones played at 0.50, away for 0.3 s, back at 0.70, switched off", headset + short + back, 0.7, nil),
        ("headphones left at 0.30 by a Stop, 0.50 before the Start, set to 0.70, away for 5 s, back at 0.30, switched off", stopped + long + back,
         0.3, nil),
        ("headphones at 0.90 before the Start, set to 0.50, away for 5 s, back at 0.90, switched off", louder + long + back, 0.9, nil),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.30, switched off", quieter + long + back, 0.3, nil),
        ("headphones at 0.50, a Stop, 0.60 and a quick Start, set to 0.30, away for 5 s, back at 0.60, switched off", headset + quick + long + back,
         0.6, nil),
        ("headphones at 0.50, a Stop, 0.60 and a quick Start, set to 0.30, away for 5 s, back at 0.50, switched off", headset + quick + long + back,
         0.5, nil),
        ("headphones at 0.30 before the Start, set to 0.80, away for 5 s, back at 0.80, a Stop", same, 0.8, 0.8),
        ("headphones at 0.09 before the Start, set to 0.80, unplugged 0.07 s after a Stop, back at 0.4 s", pulledAtStop(0.33), nil, nil),
        ("headphones at 0.09 before the Start, set to 0.80, unplugged 0.07 s after a Stop, back at 2 s", pulledAtStop(1.93), nil, nil),
        ("headphones at 0.09 before the Start, set to 0.80, unplugged 0.1 s before a Stop, back 0.21 s after it", before + pulledBefore, nil, 0.09),
        ("headphones at 0.30 before the Start, set to 0.70, killed 0.3 s after an unplug, opened, back, set to 0.20, a Start and a Stop",
         killedAway(0.3), nil, nil),
        ("headphones at 0.30 before the Start, set to 0.70, killed 2 s after an unplug, opened, back, set to 0.20, a Start and a Stop",
         killedAway(2), nil, nil),
        ("headphones played at 0.70, a Stop, the System slider to 0.10, away for 5 s, back at 0.70, a Start and a Stop", slid, 0.7, 0.7),
        ("USB at 0.30 before the Start, set to 0.80, moved to another port at 0.66, back in the first, a Stop", ports, nil, 0.3),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.30, the first start refused", quieter + long + again, 0.3, 0.3),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.30, the first start refused, set to 0.50, a Stop",
         quieter + long + setAfter(0.5), 0.3, nil),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.80, the first start refused, set to 0.20, a Stop",
         quieter + long + setAfter(0.2), 0.8, nil),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.30, set to 0.50, a Stop", quieter + long + setAfter(0.5), 0.3, nil),
        ("headphones at 0.30 before the Start, set to 0.70, away for 5 s, back at 0.80, set to 0.20, a Stop", quieter + long + setAfter(0.2), 0.8, nil),
        ("USB with nothing saved, played at 0.80 once, off, moved to another port at 0.20, played, back in the first, played", playedOnce(0.2), nil, nil),
        ("headphones at 0.10 before the Start, switched off, unplugged 0.25 s later, back at 0.70 after 0.2 s", offAndAway(0.2), 0.7, nil),
        ("headphones at 0.10 before the Start, switched off, unplugged 0.25 s later, back at 0.70 after 2 s", offAndAway(2), 0.7, nil),
        ("USB at 0.90 before the Start, moved to a port at 0.30, back in the first at 0.30, killed, opened", crashed, 0.3, nil),
        ("USB at 0.30 before the Start, set to 0.70, a Stop, 0.10 set 0.01 s later in the fade, moved to two other ports", movedTwice(0.01), nil, nil),
        ("USB at 0.30 before the Start, set to 0.70, a Stop, 0.10 set 0.24 s later, moved to two other ports", movedTwice(0.24), nil, nil),
        ("USB at 0.30 before the Start, set to 0.70, a Stop, 0.10 set 0.24 s later, to another port and back in the first at 0.30, a Start",
         awayAndBack(0.24), 0.3, nil),
        ("USB at 0.30 before the Start, set to 0.70, a Stop, 0.10 set 1.0 s later, to another port and back in the first at 0.30, a Start",
         awayAndBack(1), 0.3, nil),
        ("USB with nothing saved, played at 0.80 once, off, moved to another port at 0.90, played, back in the first, played", playedOnce(0.9), nil, nil),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, 0.10 set 0.45 s later, a Start 0.25 s after that", ownSetAgain(0.45, 0.25), nil, nil),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, 0.10 set 1.0 s later, a Start 0.25 s after that", ownSetAgain(1, 0.25), nil, nil),
        ("USB at 0.70 before the Start, a Stop, 0.90 set 0.45 s later, a Start 0.1 s after that, set to 0.10, a quit", setAndQuit(0.45, 0.1), nil, 0.7),
        ("USB at 0.70 before the Start, a Stop, 0.90 set 1.0 s later, a Start 0.1 s after that, set to 0.10, a quit", setAndQuit(1, 0.1), nil, 0.9),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyDown, 0.1, 0.9, 0.45), nil, nil),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, one key down 1.0 s later, a Start 0.25 s after that",
         oneKey(.keyDown, 0.1, 0.9, 1.0), nil, nil),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, one key up 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyUp, 0.1, 0.9, 0.45), nil, nil),
        ("USB at 0.10 before the Start, set to 0.90, a Stop, one key up 1.0 s later, a Start 0.25 s after that",
         oneKey(.keyUp, 0.1, 0.9, 1.0), nil, nil),
        ("USB at 0.00 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyDown, 0.0, 0.9, 0.45), nil, nil),
        ("USB at 1.00 before the Start, set to 0.30, a Stop, one key up 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyUp, 0.995, 0.3, 0.45), nil, nil),
        ("USB at 0.97 before the Start, set to 1.00, a Stop, one key up 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyUp, 0.97, 0.995, 0.45), nil, nil),
        ("USB at 0.03 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that",
         oneKey(.keyDown, 0.03, 0.9, 0.45), nil, nil),
        ("USB, order 4485: 0.50 before the Start, set to 0.70, a Stop, one key down 0.25 s later, a quit, one key up, a Start", keyThenQuit, nil, nil),
        ("headphones, order 48705: 0.10 before the Start, away for 0.1 s and back at 0.90, a Stop 0.1 s after that, a kill 0.25 s after it, opened",
         backAndKilled, 0.9, nil),
        ("USB equal at the Stop: 0.50 before the Start and played, a Stop, 0.60 set 0.45 s later, a Start 0.1 s after that, set to 0.30, "
            + "away for 5 s, back at 0.50, a quit", equalAtTheStop(true), 0.5, nil),
        ("USB equal at the Stop: 0.50 before the Start and played, a Stop, 0.60 set 0.45 s later, a Start 0.1 s after that, set to 0.30, a quit",
         equalAtTheStop(false), nil, nil),
        ("USB one key step lower at the Stop: 0.44 before the Start, played at 0.50, a Stop, 0.60 set 0.45 s later, a Start 0.1 s after that, "
            + "set to 0.30, a quit", stepLower, nil, nil),
        ("USB, order 32053: 0.30 before the Start, 0.50 set 0.25 s after a Stop, a Start, a Stop, 0.30 set 0.45 s later, a Start", presentAgain, nil, nil),
        ("USB, order 14600: 0.10 before the Start, set to 0.70, a Stop, one key up 0.45 s later, a Start, a Stop, one key down 0.25 s later, a Start, "
            + "a kill, opened", keysAndKill, nil, nil),
        ("headphones, order 2220 at its own times", order2220(2, 3, 0), 0.3, nil),
        ("USB, order 2204 at its own times", order2220(1, 2, 2), 0.3, nil),
        ("USB, order 14490 at its own times", order14490, 0.7, nil),
        ("USB, order 95157 at its own times", order95157, 0.5, nil),
        ("USB, order 40783 at its own times", order40783, nil, nil),
        ("USB, order 48787 at its own times", order48787, 0.9, nil),
        ("USB, order 48787 at its own times, then opened, moved back to its second port, played there, a Stop",
         order48787 + secondPortAgain, 0.9, nil),
        ("USB, order 10815 at its own times", order10815, 0.1, nil),
        ("headphones, order 9023 at its own times", order9023(2, 3, 0), nil, nil),
        ("USB, order 9025 at its own times", order9023(1, 2, 2), nil, nil),
        ("USB, order 21420 at its own times", order21420, nil, nil),
        ("USB, order 61381 at its own times", order61381, 0.9, nil),
        ("USB, order 21273 at its own times", order21273, 0.9, nil),
        ("USB, order 51105 at its own times", order51105, nil, nil),
        ("USB, order 21420 at its own times, 0.45 s after each of the first two returns", heardOnReturn(order21420), nil, nil),
        ("USB, order 21273 at its own times, 0.45 s after each of the first two returns", heardOnReturn(order21273), nil, nil),
        ("USB at 0.70 before the Start, turned down to 0.10, away for 5 s, back in the same port, a Stop", turnedDown(false), nil, nil),
        ("USB at 0.70 before the Start, turned down to 0.10, moved to another port and back in the first, a Stop", turnedDown(true), nil, nil),
        ("USB, the desktop's order 14140 at its own times", order14140, nil, nil),
        ("USB with nothing saved, 0.70 before the Start, set to 0.30, off, moved to another port 0.2 s later and back, its row never moved",
         offAndMoved(false), nil, nil),
        ("USB with nothing saved, 0.70 before the Start, its row moved, set to 0.30, off, moved to another port 0.2 s later and back",
         offAndMoved(true), nil, nil),
    ]
    // What AudioSync and 0.9.4 stand at as that step ends on the same order, and whether they stand apart at any step.
    let known: [(name: String, act: Step.Act, now: Double, then: Double, apart: Bool)] = [
        ("a Stop, 0.10 set 0.24 s later, moved to two other ports", .macVolume, 0.1, 0.3, true),
        ("a Stop, 0.10 set 0.24 s later, to another port and back in the first at 0.30, a Start", .start, 0.7, 0.1, true),
        ("a Stop, 0.10 set 1.0 s later, to another port and back in the first at 0.30, a Start", .start, 0.7, 0.7, false),
        ("a Stop, 0.10 set 0.45 s later, a Start 0.25 s after that", .start, 0.9, 0.1, true),
        ("a Stop, 0.10 set 1.0 s later, a Start 0.25 s after that", .start, 0.9, 0.9, false),
        ("a Stop, 0.90 set 0.45 s later, a Start 0.1 s after that, set to 0.10, a quit", .quit, 0.7, 0.7, false),
        ("a Stop, 0.90 set 1.0 s later, a Start 0.1 s after that, set to 0.10, a quit", .quit, 0.9, 0.9, false),
        ("0.10 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that", .start, 0.0375, 0.8375, true),
        ("0.10 before the Start, set to 0.90, a Stop, one key down 1.0 s later, a Start 0.25 s after that", .start, 0.0375, 0.0375, false),
        ("0.10 before the Start, set to 0.90, a Stop, one key up 0.45 s later, a Start 0.25 s after that", .start, 0.1625, 0.9625, true),
        ("0.10 before the Start, set to 0.90, a Stop, one key up 1.0 s later, a Start 0.25 s after that", .start, 0.1625, 0.1625, false),
        ("0.00 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that", .start, 0.9, 0.8375, true),
        ("1.00 before the Start, set to 0.30, a Stop, one key up 0.45 s later, a Start 0.25 s after that", .start, 0.3625, 0.3625, false),
        ("0.97 before the Start, set to 1.00, a Stop, one key up 0.45 s later, a Start 0.25 s after that", .start, 1, 1, true),
        ("0.03 before the Start, set to 0.90, a Stop, one key down 0.45 s later, a Start 0.25 s after that", .start, 0, 0.8375, true),
        ("one key down 0.25 s later, a quit, one key up, a Start", .start, 0.7, 0.5625, true),
        ("away for 0.1 s and back at 0.90, a Stop 0.1 s after that, a kill 0.25 s after it, opened", .launch, 0.1, 0.9, true),
        ("set to 0.30, away for 5 s, back at 0.60, switched off", .off, 0.6, 0.6, false),
        ("set to 0.30, away for 5 s, back at 0.50, a quit", .quit, 0.5, 0.5, false),
        ("0.50 before the Start and played, a Stop, 0.60 set 0.45 s later, a Start 0.1 s after that, set to 0.30, a quit", .quit, 0.5, 0.5, false),
        ("played at 0.50, a Stop, 0.60 set 0.45 s later, a Start 0.1 s after that, set to 0.30, a quit", .quit, 0.6, 0.4375, true),
        ("a Stop, 0.30 set 0.45 s later, a Start", .start, 0.5, 0.3, true),
        ("one key down 0.25 s later, a Start, a kill, opened", .launch, 0.1625, 0.1, true),
        ("order 40783 at its own times", .quit, 0.7, 0.3, true),
    ]
    var stood: [String: [(now: Double, then: Double)]] = [:], wrongReds = Array(repeating: (one: 0, two: 0), count: Rule.wrong.count)
    for way in ways {
        var seed: UInt64 = 1
        let paced = way.name.contains("at its own times"), searched = paced || way.name.contains("quick Start") || way.name.contains("before a Stop")
        if way.name.contains("quick Start") {
            // One whose Start comes before 0.9.4 puts 0.50 back.
            var kept = false
            while seed < 60, !kept {
                let first = scene(headset + quick, seed)
                walk = first
                _ = first.run()
                kept = abs((first.before.memory.found["bluetooth"] ?? -1) - 0.5) < Walk.near
                if !kept { seed += 1 }
            }
            if !kept { reds.append("the test itself: \(way.name): no Start came in time") }
        }
        if way.name.contains("before a Stop") {
            // One whose fade ends after the return.
            var fading = false
            while seed < 60, !fading {
                let first = scene(way.steps, seed)
                walk = first
                first.looked = { index in if way.steps[index].act == .stop { fading = app?.engine.stopping != nil } }
                _ = first.run()
                if !fading { seed += 1 }
            }
            if !fading { reds.append("the test itself: \(way.name): no fade went on that long") }
        }
        if !searched {
            // One whose fades end before the next act 0.24 s to 0.45 s after a Stop.
            var ended = false
            while seed < 60, !ended {
                let first = scene(way.steps, seed)
                walk = first
                ended = true
                first.looked = { index in
                    if way.steps[index].act == .stop, way.steps[index].gap > 0.2, way.steps[index].gap < 0.6, app?.engine.stopping != nil { ended = false }
                }
                _ = first.run()
                if !ended { seed += 1 }
            }
            if !ended { reds.append("the test itself: \(way.name): no fade ended in time") }
        }
        let new = scene(way.steps, seed), redsBefore = reds.count
        print("  TRACE: " + way.name)
        new.traced = true
        new.usbUnsaved = way.name.contains("nothing saved")
        if paced { new.pace = (start: 0.01, fade: 0.19) }
        new.title = way.name
        let refused = way.name.contains("refused"), refusedBefore = refusals, one = known.first { way.name.hasSuffix($0.name) }
        var reached: (step: Int, now: Double, then: Double)?
        walk = new
        var line: [String] = [], end = (now: 0.0, then: 0.0)
        // AudioSync's own sound there after each step, against 0.9.4's.
        func heard(_ uid: String) -> String {
            guard let renderer = app?.engine.renderers[uid], mac.output(uid)?.listed == true else { return ", AudioSync silent there" }
            let now = mac.loudness(uid) * renderer.gain, then = new.loudnessBefore(uid)
            return now > 0 && then > 0 ? String(format: ", plays %+.1f dB to 0.9.4", 20 * log10(now / then)) : ", plays"
        }
        let inTurn = returnsInTurn.first { way.name.contains($0.name) }?.levels
        func comesBackAt(_ unplugs: Int) -> Double? {
            guard let inTurn else { return way.returnsAt }
            return unplugs <= inTurn.count ? inTurn[unplugs - 1] : nil
        }
        new.meddles = { walk, index in
            let uid = way.name.hasPrefix("USB") ? walk.usb : "bluetooth", act = way.steps[index].act
            let unplugs = way.steps[...index].filter { $0.act == .unplug }.count
            if act == .unplug, let level = comesBackAt(unplugs) { walk.comesBack(uid, at: level) }
            if act == .plugElsewhere, let level = way.returnsAt { walk.comesBack("usb", at: level) }
            if act == .unplug, refused { walk.refusesOnce(uid) }
        }
        new.looked = { index in
            let uid = way.name.hasPrefix("USB") ? new.usb : "bluetooth", act = way.steps[index].act
            end = (now: mac.output(uid)?.position ?? -1, then: new.before.level[uid + "/0"] ?? -1)
            line.append(String(format: "\(act.rawValue) %.2f (%.2f)", end.now, end.then) + heard(uid))
            if way.name.hasPrefix("USB"), let kept = app?.localVolumeMemory.remembered[uid], let then = new.before.memory.remembered[uid] {
                line[line.count - 1] += String(format: ", remembered %.2f (%.2f)", kept, then)
            }
            stood[way.name, default: []].append(end)
            // The last such step's.
            if let one, one.act == act, !way.steps[(index + 1)...].contains(where: { $0.act == act }) { reached = (index, end.now, end.then) }
        }
        let found = judged(new)
        if let one {
            let (now, then) = (reached?.now ?? -1, reached?.then ?? -1)
            if abs(now - one.now) > Walk.near || abs(then - one.then) > Walk.near {
                reds.append(String(format: "\(way.name): %.4f, %.4f in 0.9.4, not %.4f and %.4f", now, then, one.now, one.then))
            }
        }
        for red in found { reds.append("\(way.name): \(red.title), \(red.detail)") }
        if refused, refusals == refusedBefore { reds.append("the test itself: \(way.name): no start was refused") }
        for name in new.allowances { print("    allowed: \(name)") }
        print("    as 0.9.4 does it half a second later: \(new.later.keys.sorted()), apart from it by the let-go alone: \(new.onlyLetGo.keys.sorted())")
        for index in Rule.wrong.indices {
            if new.wrongOffModel.contains(index) { wrongReds[index].one += 1 }
            if new.wrongHarm.contains(index) { wrongReds[index].two += 1 }
        }
        if found.isEmpty, !paced, new.isApart != (one?.apart ?? false) {
            reds.append("\(way.name): " + (new.isApart ? "not as in 0.9.4 on the same order" : "as in 0.9.4 on the same order already"))
        }
        print("  \(way.name) (0.9.4's): " + line.joined(separator: "; "))
        for port in new.bothWays.keys.sorted() where port.hasPrefix(way.name.hasPrefix("USB") ? "usb" : "bluetooth") {
            print(new.inBoth(port))
            if paced { print("    \(port): " + new.standsApart(port)) }
        }
        if way.name.contains("one key"), let start = way.steps.lastIndex(where: { $0.act == .start }), let stands = stood[way.name], stands.count > start {
            print(String(format: "  \(way.name): plays after the last Start at %.4f, 0.9.4 at %.4f", stands[start].now, stands[start].then))
        }
        if reds.count > redsBefore {
            let fades = new.ports.keys.filter { $0.hasPrefix(way.name.hasPrefix("USB") ? "usb" : "bluetooth") }.sorted().map { $0 + new.fades($0) }
            print("  red, \(way.name): " + fades.joined(separator: "; "))
        }
        if let ends = way.ends, abs(end.then - ends) > Walk.near { reds.append(String(format: "the test itself: \(way.name): 0.9.4 ends at %.2f, not %.2f", end.then, ends)) }
    }
    for (rule, red) in zip(Rule.wrong, wrongReds) {
        print("  a wrong rule, \(rule.rawValue): red against the model in \(red.one) of these \(ways.count) scenes, louder than 0.9.4 and the last level in \(red.two)")
    }
    // The same with both faults, the first start refused and the volume unreadable: where 0.9.4 stands with them.
    for way in ways where !way.name.contains("refused") {
        let faulty = way.name.replacingOccurrences(of: ", set to 0.50, a Stop", with: ", the first start refused, set to 0.50, a Stop")
            .replacingOccurrences(of: ", set to 0.20, a Stop", with: ", the first start refused, set to 0.20, a Stop")
        guard faulty != way.name, let sound = stood[way.name], let fault = stood[faulty] else { continue }
        for (step, moment) in [(sound.count - 3, "back"), (sound.count - 2, "set"), (sound.count - 1, "after the Stop")] {
            print(String(format: "  \(way.name), \(moment): readable and accepted %.2f, %.2f in 0.9.4; both faults %.2f, %.2f in 0.9.4",
                         sound[step].now, sound[step].then, fault[step].now, fault[step].then))
            if abs(fault[step].now - fault[step].then) > Walk.near {
                reds.append(String(format: "\(faulty), \(moment): %.2f, %.2f in 0.9.4", fault[step].now, fault[step].then))
            }
        }
    }
    return reds
}

/// A listed USB speaker whose volume can't be read as the fade after a Stop ends, and can again before 0.6 s: its own volume
/// goes back then, as in 0.9.4. Returns what is red.
func unreadAsTheFadeEnds() -> [String] {
    var reds: [String] = []
    for (own, his) in [(0.83, 0.4), (0.4, 0.83)] {
        let what = String(format: "USB from %.2f, set to %.2f, not read as the fade ends", own, his)
        // A plug with nothing unplugged does nothing. Seeds whose fade ends outside the 0.5 s are left out.
        var ended = false
        for seed in 1...40 where !ended {
            let new = scene([(.macVolume, 1, own, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, his, 2), (.stop, 0, 0, 0.01),
                             (.plug, 0, 1, 0.5), (.plug, 0, 1, 4)], UInt64(seed))
            walk = new
            var fading = false, end = (now: 0.0, then: 0.0)
            new.meddles = { _, index in
                guard let usb = mac.index(of: "usb"), index >= 4 else { return }
                mac.outputs[usb].readable = index != 4
            }
            new.looked = { index in
                guard let usb = mac.index(of: "usb"), index >= 4 else { return }
                if index == 4 { fading = app?.engine.stopping != nil }
                if index == 5 { ended = fading && app?.engine.stopping == nil }
                end = (now: mac.outputs[usb].position, then: new.before.level["usb/0"] ?? -1)
            }
            let found = judged(new)
            guard ended else { continue }
            print("  \(what), seed \(seed): " + String(format: "ends at %.2f, %.2f in 0.9.4", end.now, end.then))
            for red in found { reds.append("\(what): \(red.title), \(red.detail)") }
            for level in [end.now, end.then] where abs(level - own) > Walk.near { reds.append("\(what): ends at \(level), not \(own)") }
        }
        if !ended { reds.append("the test itself: \(what): no fade ended then") }
    }
    return reds
}

/// Every volume of a watched output from `since` on, and when it came, counted from there.
func changes(_ heard: [Walk.Heard], since: Double, _ volume: KeyPath<Walk.Heard, Double>) -> [(at: Double, level: Double)] {
    var came: [(at: Double, level: Double)] = []
    for now in heard {
        let level = now[keyPath: volume]
        if let last = came.last, abs(last.level - level) < Walk.near { continue }
        came.append((at: now.at - since, level: level))
    }
    return came
}
/// The same in words, with how long each stood.
func spells(_ heard: [Walk.Heard], since: Double, _ volume: KeyPath<Walk.Heard, Double>) -> String {
    let came = changes(heard, since: since, volume)
    var words: [String] = []
    for (index, one) in came.enumerated() {
        let long: String = index + 1 < came.count ? String(format: " for %.3f s", came[index + 1].at - one.at) : " to the end"
        words.append(String(format: "%.3f s ", one.at) + String(format: "%.2f", one.level) + long)
    }
    return words.joined(separator: ", ")
}

/// Where the watched output, at `port`, stands apart from 0.9.4 in `heard` by the let-go at a Stop's fade end: AudioSync puts the own volume
/// back then, no higher than what was read, and 0.9.4 puts back that same one 0.6 s after that Stop. Returns each one, in seconds from
/// `since`, and the first difference that isn't one.
func byTheLetGo(_ played: Walk, _ heard: [Walk.Heard], _ port: String, since: Double) -> (named: [String], red: String?) {
    let close = 0.002
    var named: [String] = [], next = 0
    func apart(_ now: Walk.Heard) -> Bool { abs(now.volume - now.volume094) > Walk.near }
    while let from = heard.indices.first(where: { $0 >= next && apart(heard[$0]) }) {
        let start = heard[from], end = heard[from...].firstIndex(where: { !apart($0) }) ?? heard.endIndex
        let red = String(format: "%.2f, %.2f in 0.9.4, from %.3f s on", start.volume, start.volume094, start.at - since)
        let letGo = played.letGoes[port]?.first(where: { abs($0.at - start.at) <= close })
        let fade = played.fadesEnded[port]?.first(where: { abs($0.at - start.at) <= close })
        guard let letGo, let fade, let reads = fade.reads, fade.found <= reads,
              heard[from..<end].allSatisfy({ abs($0.volume - fade.found) <= Walk.near }) else { return (named, red) }
        let due = played.stepAt[letGo.stopStep] + LocalVolumeMemory.putBackAfterS
        guard end < heard.endIndex, abs(heard[end].at - due) <= close, abs(heard[end].volume094 - fade.found) <= Walk.near else { return (named, red) }
        named.append(String(format: "%.4f back at %.3f s, at a Stop's fade end, from the %.4f read; by 0.9.4 at %.3f s", fade.found, fade.at - since, reads,
                            heard[end].at - since))
        next = end
    }
    return (named, nil)
}

/// An order played again with 0.9.4's let-go early takes the order's own choices; with one draw shifted, missing or extra it is red. Returns what is red.
func shiftedDraw() -> [String] {
    let new = scene([(.macVolume, 1, 0.2, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2), (.stop, 0, 0, 0.25), (.start, 0, 0, 4), (.stop, 0, 0, 4)], 1)
    walk = new
    var reds = judged(new).map { "a Start 0.25 s after a Stop: \($0.title), \($0.detail)" }
    guard let found = shifted(new, "usb/0") else { return reds + ["the test itself: the order for a shifted draw isn't played again"] }
    func other(slips: Bool = false, _ change: (inout [Walk.Choice]) -> Void = { _ in }) -> String? {
        let again = new.replay(found.early)
        again.slips = slips
        walk = again
        _ = again.run()
        walk = new
        change(&again.choices)
        return again.otherwise(than: new)?.detail
    }
    let same = other(), late = other(slips: true)
    // The second Stop is the last step: the number of fades alone would lay a missing first one on it.
    let first = new.choices.firstIndex { $0.what == "a Stop's fade" } ?? 0
    let missing = other { $0.remove(at: first) }, extra = other { $0.insert($0[first], at: first) }
    for (name, found) in [("missing", missing), ("extra", extra)] {
        print("  one draw \(name) before the last step: \(found ?? "not red")")
        if found == nil { reds.append("the test itself: one draw \(name) before the last step isn't red") }
    }
    print("  an order played again: \(same ?? "the same \(new.choices.count) choices"); with one draw shifted: \(late ?? "not red")")
    // The headphones, plugged in, can't be started on for 0.5 s: the wait for a fade's end may not pass that time for them.
    let jacked = drawn(24868)
    var drawnAgain: [String] = []
    for loose in [false, true] {
        let new = Walk(jacked)
        walk = new
        _ = new.run()
        var others: [String] = [], replays = 0
        for port in new.letGoes.keys.sorted() {
            guard let found = shifted(new, port) else { continue }
            let again = new.replay(found.early)
            again.loose = loose
            walk = again
            _ = again.run()
            walk = new
            replays += 1
            if let other = again.otherwise(than: new) { others.append(port + ": " + other.detail) }
        }
        drawnAgain.append(others.joined(separator: "; "))
        print("  seed 24868, \(replays) replays, " + (loose ? "nothing waiting: " : "all but the fade waiting: ") + (others.isEmpty ? "the same choices" : drawnAgain.last ?? ""))
    }
    if !drawnAgain[0].isEmpty { reds.append("the test itself: seed 24868, \(drawnAgain[0])") }
    if drawnAgain[1].isEmpty { reds.append("the test itself: seed 24868 isn't red with nothing waiting") }
    if let same { reds.append("the test itself: \(same)") }
    if late == nil { reds.append("the test itself: a shifted draw isn't red") }
    return reds
}

/// The three orders louder than in 0.9.4 and than the user's last level: each named by what the user does in it, red without that name.
func louderThanBothOrders() -> [String] {
    var reds: [String] = []
    let before = (known: knownLouder, orders: louderOrders, played: louderIn)
    let orders: [(seed: UInt64, known: KnownLouder)] = [(24540, .changedBack), (21029, .changedBack), (7564, .setInAStart)]
    for one in orders {
        for named in [true, false] {
            knownLouder = Set(KnownLouder.allCases)
            if !named { knownLouder.remove(one.known) }
            louderOrders = [:]
            let found = play(drawn(one.seed)).filter { $0.cause == louderThanBoth }, names: [String] = louderOrders[one.known] ?? []
            let what: String = found.first.map { "red, " + $0.detail } ?? "not red"
            print("  seed \(one.seed), \(named ? "with its cause" : "without it"): \(what)")
            for name in names { print("    named: " + name) }
            if named != found.isEmpty || named == names.isEmpty {
                reds.append("the test itself: seed \(one.seed) is \(found.isEmpty ? "not " : "")red \(named ? "with" : "without") its cause")
            }
        }
    }
    // As step 21 of 7564 ends, step 22's change comes at the same time: no change of step 21's, but the last one from step 22 on.
    knownLouder = Set(KnownLouder.allCases)
    for byTime in [true, false] {
        setsByTime = byTime
        let found = play(drawn(7564)).filter { $0.cause == louderThanBoth }
        print("  seed 7564, the user's changes by their \(byTime ? "time" : "number"): " + (found.first.map { "red, " + $0.detail } ?? "not red"))
        if found.isEmpty == byTime { reds.append("the test itself: seed 7564 is \(byTime ? "not " : "")red with the changes by their \(byTime ? "time" : "number")") }
    }
    let all = walk.moments["built-in/0"] ?? []
    if let index = all.firstIndex(where: { $0.key == 44 }), index > 0 {
        let rests = all[index - 1], set = all[index]
        let again = Walk.Moment(key: set.key, now: rests.now, then: set.then, his: set.his, came: set.came, at: set.at, fading: set.fading, wrong: set.wrong,
                                tag: set.tag, inAStart: set.inAStart, rests: rests.rests, sets: set.sets)
        let counts = set.at == rests.at && set.sets == rests.sets + 1 && abs(set.his - 0.59) <= Walk.near && abs(rests.his - 0.7275) <= Walk.near
        let named = KnownLouder.allCases.contains { $0.explains(walk, "built-in/0", again) }, before = KnownLouder.setInAStart.explains(walk, "built-in/0", rests)
        print(String(format: "    his last at %.2f s: %.4f as step 21 ends, %.4f right after step 22; ", set.at - 1000, rests.his, set.his)
            + String(format: "at %.4f then it is \(before ? "named" : "red"), still there after his change it is \(named ? "named" : "red")", rests.now))
        if !counts || named || !before { reds.append("the test itself: a change at the same time doesn't count as the user's last one from its own step on") }
    } else {
        reds.append("the test itself: seed 7564 has no step 22 at the Mac's speakers")
    }
    (knownLouder, louderOrders, louderIn) = (before.known, before.orders, before.played)
    return reds
}

/// The scenes in which a level the user set between the two let-goes comes back as the own one: named by exactly that, red without the name, and the
/// name gone with any of its values changed. With no change of the user's between the two let-goes, both end the same. Returns what is red.
func ownByAChange() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    func quick(_ after: Double) -> Scene {
        [(.macVolume, 1, 0.4, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.83, 2), (.stop, 0, 0, after),
         (.macVolume, 1, 0.55, 0.02), (.start, 0, 0, 0.2), (.plug, 0, 1, 4), (.macVolume, 1, 0.2, 2), (.stop, 0, 0, 4)]
    }
    func stepLower(_ after: Double) -> Scene {
        [(.macVolume, 1, 0.5, 0.5), (.defaultOutput, 1, 0, 0.5), (.keyDown, 0, 0, 0.5), (.on, 0, 0, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2),
         (.stop, 0, 0, after), (.macVolume, 1, 0.6, 0.1), (.start, 0, 0, 4), (.macVolume, 1, 0.3, 2), (.quit, 0, 0, 2)]
    }
    func keysAndKill(_ after: Double, _ second: Double) -> Scene {
        [(.macVolume, 1, 0.1, 0.5), (.defaultOutput, 1, 0, 0.5), (.on, 0, 0, 1.5), (.on, 2, 0, 0.25), (.macVolume, 1, 0.7, 0.7), (.stop, 0, 0, after),
         (.keyUp, 0, 0, 0.7), (.start, 0, 0, 1.5), (.stop, 0, 0, second), (.keyDown, 0, 0, 0.45), (.start, 0, 0, 0.25), (.kill, 0, 0, 2), (.launch, 0, 0, 4)]
    }
    let first = "0.40, played at 0.83, 0.55 set %.2f s after the Stop", lower = "0.44, played at 0.50, 0.60 set %.2f s after the Stop"
    let keys = "order 14600, its key up %.2f s after the Stop", bothKeys = ", its key down as soon after the next"
    // Where both have to end; nil: only at the same volume.
    let ways: [(name: String, after: Double, steps: Scene, now: Double?, then: Double?)] = [
        (first, 0.3, quick(0.3), 0.55, 0.4), (first, 0.05, quick(0.05), nil, nil), (first, 0.7, quick(0.7), 0.55, 0.55),
        (lower, 0.45, stepLower(0.45), 0.6, 0.4375), (lower, 0.05, stepLower(0.05), nil, nil), (lower, 0.7, stepLower(0.7), 0.6, 0.6),
        (keys, 0.45, keysAndKill(0.45, 0.25), 0.1625, 0.1),
        (keys + bothKeys, 0.05, keysAndKill(0.05, 0.05), nil, nil), (keys + bothKeys, 0.7, keysAndKill(0.7, 0.7), nil, nil),
        // Its key down still comes between the two let-goes: AudioSync keeps that press, 0.9.4 writes over it.
        (keys, 0.05, keysAndKill(0.05, 0.25), 0.0375, 0.1),
    ]
    let kept = (known: knownLouder, orders: louderOrders, moments: louderMoments, played: louderIn), usb = "usb/0"
    var reds: [String] = []
    for way in ways {
        let title = "USB from " + String(format: way.name, way.after), inTheWindow = way.after > 0.1 && way.after < 0.6
        // One whose fades go on for a change 0.05 s after a Stop and are over for a later one, and whose Start opens before 0.6 s where it can.
        let picked = (1...60).first { number -> Bool in
            let new = scene(way.steps, UInt64(number))
            var fits = true
            new.looked = { index in
                let one = way.steps[index]
                if one.act == .stop, one.gap < 1, (app?.engine.stopping != nil) != (one.gap < 0.1) { fits = false }
                if one.act == .start, one.gap == 0.2, inTheWindow, app?.engine.isRunning != true { fits = false }
            }
            walk = new
            _ = new.run()
            return fits
        }
        guard let seed = picked else {
            reds.append("the test itself: \(title): no fade and Start came in time")
            continue
        }
        func played(traced: Bool) -> (walk: Walk, reds: [Red]) {
            let new = scene(way.steps, UInt64(seed))
            (new.title, new.traced) = (title, traced)
            walk = new
            return (walk: new, reds: judged(new))
        }
        (knownLouder, louderIn) = (Set(KnownLouder.allCases), [:])
        print("  TRACE: " + title)
        let (new, found) = played(traced: true), named = louderIn[.ownByAChange]?.contains(title) == true
        let end = (now: new.moments[usb]?.last?.now ?? -1, then: new.moments[usb]?.last?.tag ?? -1), his = new.moments[usb]?.last?.his ?? -1
        print(new.inBoth(usb))
        print(String(format: "  \(title), seed \(seed): ends at %.4f, %.4f in 0.9.4, set to %.4f last, ", end.now, end.then, his)
            + (named ? "named" : "no name"))
        for red in found { reds.append("\(title): \(red.title), \(red.detail)") }
        if named != inTheWindow { reds.append("the test itself: \(title) is \(named ? "" : "not ")named") }
        if let now = way.now, let then = way.then {
            if abs(end.now - now) > Walk.near || abs(end.then - then) > Walk.near {
                reds.append(String(format: "\(title): ends at %.4f, %.4f in 0.9.4, not %.4f and %.4f", end.now, end.then, now, then))
            }
        } else if abs(end.now - end.then) > Walk.near {
            reds.append(String(format: "\(title): ends at %.4f, %.4f in 0.9.4, not the same", end.now, end.then))
        }
        if way.now == 0.0375, abs(his - 0.0375) > Walk.near { reds.append(String(format: "\(title): set to %.4f last, not to where it ends", his)) }
        guard inTheWindow else { continue }
        knownLouder.remove(.ownByAChange)
        let without = played(traced: false).reds.first { $0.cause == louderThanBoth }
        print("    without the name: " + (without.map { "red, " + $0.detail } ?? "not red"))
        if without == nil { reds.append("the test itself: \(title) isn't red without the name") }
        // The name with one of its values another.
        guard let moment = new.moments[usb]?.first(where: { $0.now > max($0.tag, $0.his) + Walk.near && KnownLouder.ownByAChange.explains(new, usb, $0) }),
              let sets = new.ports[usb]?.set, let one = new.letGoes[usb]?.first, let index = sets.firstIndex(where: { $0.at >= one.at && $0.at < one.due }),
              let founds = new.founds[usb], let writes = new.writes[usb] else {
            reds.append("the test itself: \(title): nothing to change")
            continue
        }
        func still(now: Double = 0, at: Double = 0) -> Bool {
            let other = Walk.Moment(key: moment.key, now: moment.now + now, then: moment.then, his: moment.his, came: moment.came, at: moment.at + at,
                                    fading: moment.fading, wrong: moment.wrong, tag: moment.tag, inAStart: moment.inAStart, rests: moment.rests, sets: moment.sets)
            return KnownLouder.ownByAChange.explains(new, usb, other)
        }
        var others: [(what: String, named: Bool)] = [("another volume there", still(now: 0.01)), ("before anything was given back", still(at: -moment.at))]
        new.ports[usb]?.set[index].level += 0.01
        others.append(("another level set", still()))
        new.ports[usb]?.set = sets
        new.ports[usb]?.set[index].at = one.due
        others.append(("set as late as 0.9.4's let-go", still()))
        new.ports[usb]?.set[index].at = one.at - 0.001
        others.append(("set before AudioSync's let-go", still()))
        new.ports[usb]?.set = sets
        new.founds[usb] = founds.map { (at: $0.at, level: $0.level.map { $0 + 0.01 }) }
        others.append(("another level found by the Start", still()))
        new.founds[usb] = founds
        new.writes[usb] = writes.map { (at: $0.at, level: $0.level + 0.01) }
        others.append(("another level given back", still()))
        new.writes[usb] = writes
        if !still() { reds.append("the test itself: \(title) isn't named as it was") }
        print("    named with " + others.map { "\($0.what): \($0.named ? "yes" : "no")" }.joined(separator: "; "))
        for other in others where other.named { reds.append("the test itself: \(title) is named with \(other.what)") }
    }
    (knownLouder, louderOrders, louderMoments, louderIn) = (kept.known, kept.orders, kept.moments, kept.played)
    return reds
}

/// The USB speaker found at `own` is played at another volume: in a session begun with no speaker on, whose first is that one, and in one whose
/// capture is lost under it, then AudioSync started again. A Stop leaves it at `own`, in both. The source itself isn't in this test: no volume here
/// is worked out from it. Returns what is red.
func firstSpeakerAndLostCapture() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    for (own, his) in [(0.3, 0.7), (0.7, 0.3)] {
        for isDefault in [false, true] {
            for loses in [false, true] {
                let set: Scene = [(.macVolume, 1, own, 0.5), (.defaultOutput, isDefault ? 1 : 0, 0, 0.5)]
                let begin: Scene = loses ? [] : [(.start, 0, 0, 3)], play: Scene = [(.on, 2, 0, 4), (.macVolume, 1, his, 2)]
                let last: Scene = loses ? [(.captureLost, 0, 0, 4), (.start, 0, 0, 4), (.stop, 0, 0, 4)] : [(.stop, 0, 0, 4)]
                let new = scene(set + begin + play + last, 1), on = set.count + begin.count, lost = on + play.count
                walk = new
                new.pace = (start: 0.3, fade: 0.19)
                let title = String(format: "USB from %.2f, \(isDefault ? "the default output, " : "")played at %.2f, ", own, his)
                    + (loses ? "the capture lost, started again, a Stop" : "the first speaker of a session begun with none, a Stop")
                new.title = title
                (new.watched, new.watchedOutput) = (on - 1, "usb")
                var asItSays = true
                new.looked = { index in
                    let running = app?.engine.isRunning == true, plays = app?.engine.startedOutputUIDs.contains("usb") == true
                    if !loses, index == on - 1 { asItSays = asItSays && running && !plays }
                    if index == on + 1 || loses && index == lost + 1 { asItSays = asItSays && plays }
                    if index == lost { asItSays = asItSays && !running }
                }
                for red in judged(new) { reds.append("\(title): \(red.title), \(red.detail)" + new.endsAt("usb/0")) }
                print("  " + title + new.endsAt("usb/0"))
                let since = new.stepAt[on - 1]
                print("    AudioSync: " + spells(new.heard, since: since, \.volume))
                print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
                print(new.inBoth("usb/0"))
                for name in new.allowances { print("    allowed: \(name)") }
                if !asItSays { reds.append("the test itself: \(title) isn't played as it says") }
                guard let end = new.moments["usb/0"]?.last, abs(end.now - own) <= Walk.near, abs(end.tag - own) <= Walk.near else {
                    reds.append(title + String(format: ": doesn't end at %.2f in both", own) + new.endsAt("usb/0"))
                    continue
                }
            }
        }
    }
    return reds
}

/// The USB speaker found at `own` plays at 0.50 and becomes the Mac's default output; its row goes off 0.5 s or 5 s later, and stays off or
/// comes on again 0.1 s after that. Returns what is red.
func offAfterTheDefaultMoves() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    for own in [0.9, 0.2] {
        for wait in [0.5, 5] {
            for again in [false, true] {
                let first: Scene = [(.macVolume, 1, own, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2), (.defaultOutput, 1, 0, wait)]
                let last: Scene = again ? [(.off, 2, 0, 0.1), (.on, 2, 0, 4)] : [(.off, 2, 0, 4)]
                let new = scene(first + last, 1), off = first.count
                walk = new
                new.pace = (start: 0.3, fade: 0.19)
                let title = String(format: "USB from %.2f, played at 0.50, made the default output, off %.1f s later", own, wait)
                    + (again ? ", on again after 0.1 s" : "")
                new.title = title
                (new.watched, new.watchedOutput) = (off, "usb")
                var chosen = false, plays = false
                new.looked = { index in
                    let started = app?.engine.startedOutputUIDs.contains("usb") == true
                    if index == off - 1 { chosen = started && mac.defaultUID == "usb" }
                    if index == off + last.count - 1 { plays = started }
                }
                for red in judged(new) { reds.append("\(title): \(red.title), \(red.detail)" + new.endsAt("usb/0")) }
                let since = new.stepAt[off], wanted = again ? 0.5 : own
                print("  " + title + new.endsAt("usb/0"))
                print("    AudioSync: " + spells(new.heard, since: since, \.volume))
                print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
                for name in new.allowances { print("    allowed: \(name)") }
                if !chosen || plays != again { reds.append("the test itself: \(title) isn't played as it says") }
                guard let end = new.moments["usb/0"]?.last, abs(end.now - wanted) <= Walk.near, abs(end.tag - wanted) <= Walk.near else {
                    reds.append(title + String(format: ": doesn't end at %.2f in both", wanted) + new.endsAt("usb/0"))
                    continue
                }
            }
        }
    }
    return reds
}

/// The USB speaker found at 0.30 plays at 0.70; a Stop, and it is on again or AudioSync started 0.1 to 0.7 s later, nothing else touched: it
/// plays at 0.70 from its first sound to the next Stop, however low it stood in between, and that Stop leaves it at 0.30. Returns what is red.
func againRightAfterAStop() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    for isDefault in [false, true] {
        for (again, how) in [(Step.Act.on, "on again"), (Step.Act.start, "started")] {
            for gap in [0.1, 0.2, 0.3, 0.5, 0.7] {
                let own: Scene = [(.macVolume, 1, 0.3, 0.5), (.defaultOutput, isDefault ? 1 : 0, 0, 0.5)]
                let play: Scene = [(.on, 2, 0, 4), (.macVolume, 1, 0.7, 2), (.stop, 0, 0, gap), (again, again == .on ? 2 : 0, 0, 4), (.stop, 0, 0, 4)]
                let new = scene(own + play, 1), stop = own.count + 2
                walk = new
                new.pace = (start: 0.3, fade: 0.19)
                let title = "USB\(isDefault ? ", the default output," : "") from 0.30, played at 0.70, a Stop, \(how) after \(gap) s"
                new.title = title
                (new.watched, new.watchedOutput) = (stop, "usb")
                var levels = (now: -1.0, then: -1.0), plays = false
                new.looked = { index in
                    guard index == stop + 1 else { return }
                    plays = app?.engine.startedOutputUIDs.contains("usb") == true
                    levels = (now: mac.output("usb")?.position ?? -1, then: new.before.level["usb/0"] ?? -1)
                }
                for red in judged(new) { reds.append("\(title): \(red.title), \(red.detail)" + new.endsAt("usb/0")) }
                let since = new.stepAt[stop], next = new.stepAt[stop + 2]
                print("  " + title + String(format: ": plays at %.2f, %.2f in 0.9.4", levels.now, levels.then) + new.endsAt("usb/0"))
                print("    AudioSync: " + spells(new.heard, since: since, \.volume))
                print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
                let sound = new.heard.first { $0.ours > 0 && $0.at > since + gap }
                print("    AudioSync's sound there again: " + (sound.map { String(format: "%.3f s", $0.at - since) } ?? "never"))
                if !plays { reds.append("the test itself: \(title): doesn't play again") }
                if let quiet = new.heard.first(where: { $0.ours > 0 && $0.at > since + gap && $0.at < next && abs($0.volume - 0.7) > Walk.near }) {
                    reds.append(title + String(format: ": plays at %.2f, %.3f s after the Stop", quiet.volume, quiet.at - since) + new.endsAt("usb/0"))
                }
                let end = new.moments["usb/0"]?.last
                for (name, level, wanted) in [("plays at", levels.now, 0.7), ("plays in 0.9.4 at", levels.then, 0.7), ("ends at", end?.now ?? -1, 0.3),
                                              ("ends in 0.9.4 at", end?.tag ?? -1, 0.3)] where abs(level - wanted) > Walk.near {
                    reds.append(title + String(format: ": \(name) %.2f, not %.2f", level, wanted) + new.endsAt("usb/0"))
                }
            }
        }
    }
    return reds
}

/// AudioSync's sound on the watched output, one entry a session there: when its copy started, and how long it plays under the user's last volume
/// from then on, in AudioSync and in 0.9.4.
func sessions(_ sounding: [Walk.Sounding], until end: Double) -> [(first: Walk.Sounding, under: Double, under094: Double)] {
    var all: [(first: Walk.Sounding, under: Double, under094: Double)] = []
    for (index, now) in sounding.enumerated() where now.number != nil && now.started {
        let goesOn = index > 0 && sounding[index - 1].started && sounding[index - 1].number == now.number
        if !goesOn { all.append((first: now, under: 0, under094: 0)) }
        let next: Double = index + 1 < sounding.count ? sounding[index + 1].at : end
        if now.level < now.his - Walk.near { all[all.count - 1].under += next - now.at }
        if now.level094 < now.his - Walk.near { all[all.count - 1].under094 += next - now.at }
    }
    return all
}

/// A speaker found at 0.52 plays at 0.83, then a Stop or its row Off, and it is on again or AudioSync started 0.1 to 2 s later, for 10 s, then a
/// Stop: at 0.83 from its first sample and after 10 s, and left at 0.52, in both. Then five orders in which a volume stood under the user's, only
/// their values. Returns what is red.
func onAgainAtHis() -> [String] {
    print("  the first sample is the moment the stand-in's copy of a speaker has started, 0.02 to 0.4 s after it is attached")
    let speakers: [(uid: String, volume: Int, row: Int)] = [("usb", 1, 2), ("built-in", 0, 0), ("bluetooth", 2, 3)]
    let ways: [(name: String, last: Step.Act, again: Step.Act)] = [("Stop, On", .stop, .on), ("Stop, Start", .stop, .start), ("Off, On", .off, .on)]
    var reds: [String] = [], count = 0, redScenes = 0
    for speaker in speakers {
        for way in ways {
            for (fade, start) in [(0.03, 0.06), (0.2, 0.06), (0.45, 0.06), (0.03, 1.5), (0.2, 1.5), (0.45, 1.5)] {
                for gap in [0.1, 0.26, 0.4, 0.55, 0.7, 1, 2] {
                    let found = onAgain(speaker, way, fade: fade, start: start, gap: gap)
                    count += 1
                    if !found.isEmpty { redScenes += 1 }
                    reds += found
                }
            }
        }
    }
    print("  \(count) scenes, red \(redScenes)")
    if count != 378 { reds.append("the test itself: \(count) scenes on again, not 378") }
    for (seed, uid) in [(16575, "built-in"), (12158, "bluetooth"), (17185, "usb"), (17720, "usb"), (11394, "built-in")] {
        let new = Walk(drawn(UInt64(seed)))
        walk = new
        (new.watched, new.watchedOutput) = (0, uid)
        _ = new.run()
        print("  seed \(seed), \(uid)" + new.endsAt("\(uid)/0"))
        for one in sessions(new.sounding, until: mac.clock.now) {
            print(String(format: "    first sample at %.3f s, at %.2f|%.2f in 0.9.4, his %.2f; under his from then on for %.3f|%.3f s",
                         one.first.at - 1000, one.first.level, one.first.level094, one.first.his, one.under, one.under094))
        }
    }
    return reds
}
/// One of those scenes; `lowered`: something else holds the volume at 0.40 from the act that brings it back on, and leaves it at 0.70 after the last Stop.
func onAgain(_ speaker: (uid: String, volume: Int, row: Int), _ way: (name: String, last: Step.Act, again: Step.Act),
             fade: Double, start: Double, gap: Double, lowered: Bool = false) -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    let first: Scene = [(.macVolume, speaker.volume, 0.52, 0.5), (.on, speaker.row, 0, 4), (.macVolume, speaker.volume, 0.83, 2)]
    let last: Scene = [(way.last, speaker.row, 0, gap), (way.again, speaker.row, 0, 10), (.stop, 0, 0, 4)]
    let new = scene(first + last, 1), stop = first.count
    walk = new
    new.pace = (start: start, fade: fade)
    let title = "\(speaker.uid), \(way.name) after \(gap) s, fade \(fade), start \(start)"
    new.title = title
    (new.watched, new.watchedOutput) = (stop, speaker.uid)
    if lowered {
        func holds(_ level: Double, after seconds: Double) {
            mac.clock.after(seconds) {
                guard let index = mac.index(of: speaker.uid) else { return }
                mac.outputs[index].level[mac.outputs[index].source] = level
            }
        }
        new.meddles = { _, index in
            if index == stop { for tick in 1..<990 { holds(0.4, after: Double(tick) * 0.01) } }
            if index == stop + 1 { holds(0.7, after: 3.9) }
        }
    }
    var reds = judged(new).map { "\(title): \($0.title), \($0.detail)" }
    let since = new.stepAt[stop], again = new.stepAt[stop + 1], ends = new.stepAt[stop + 2]
    let music = new.sounding.last { $0.at < ends }, end = new.moments["\(speaker.uid)/0"]?.last
    guard let one = sessions(new.sounding.filter { $0.at >= again && $0.at < ends }, until: ends).last, let music, let end else {
        return reds + ["\(title): doesn't play again"]
    }
    let values: [(name: String, now: Double, then: Double, wanted: Double)] = [
        ("at the first sample", one.first.level, one.first.level094, 0.83), ("after 10 s", music.level, music.level094, 0.83), ("at the END", end.now, end.tag, 0.52),
    ]
    let line: String = values.map { String(format: "\($0.name) %.2f|%.2f in 0.9.4", $0.now, $0.then) }.joined(separator: ", ")
    print("  \(title): " + String(format: "first sample %.3f s, ", one.first.at - since) + line)
    for value in values where abs(value.now - value.wanted) > Walk.near || abs(value.then - value.wanted) > Walk.near {
        reds.append("\(title): not at \(value.wanted) \(value.name): " + line)
    }
    return reds
}

/// Master at 55 and every row at 90, out of a file 0.9.4 wrote or set by the user: each speaker's gain is the one v0.9.4's own code gives while the
/// Mac's volume moves and is muted, another output becomes the default, and after a preset. Returns what is red.
func oldMaster() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let keys = ["lc:built-in", "lc:usb", "ap:native:kitchen", "ap:native:hall"]
    func rows(_ row: Double) -> [String: Double] { Dictionary(uniqueKeysWithValues: (keys + ["cc:" + Walk.cast]).map { ($0, row) }) }
    let quieter = KeptPreset(id: "quieter", members: keys.map { KeptPreset.Member(key: $0, own: 40, before: 40) }, zones: [:], master: 30)
    let moves: Scene = [
        (.start, 0, 0, 6), (.macVolume, 0, 0.25, 1), (.macVolume, 1, 0.75, 1), (.macVolume, 0, 0.95, 1), (.macMute, 0, 0, 1), (.macMute, 0, 0, 1),
        (.defaultOutput, 1, 0, 2), (.macVolume, 1, 0.3, 1), (.macMute, 1, 0, 1), (.macMute, 1, 0, 1), (.defaultOutput, 0, 0, 2),
        (.stop, 0, 0, 4), (.start, 0, 0, 6), (.quit, 0, 0, 1), (.launch, 0, 0, 2), (.start, 0, 0, 6),
    ]
    let last: Scene = [(.preset, 0, 0, 4), (.macVolume, 0, 0.5, 1), (.macMute, 0, 0, 1), (.stop, 0, 0, 4)]
    let byHand: Scene = [(.master, 0, 0.55, 0.5), (.row, 0, 0.9, 0.2), (.row, 2, 0.9, 0.2), (.row, 5, 0.9, 0.2), (.row, 6, 0.9, 0.2), (.row, 7, 0.9, 0.2)]
    for fromFile in [true, false] {
        let steps: Scene = (fromFile ? [] : byHand) + moves + last, begins = fromFile ? 0 : byHand.count, preset = begins + moves.count
        let new = scene(steps, 5), title = "Master 55, every row 90, " + (fromFile ? "from a file of 0.9.4" : "set by the user")
        new.opening = Opening(rows: rows(fromFile ? 90 : 60), zones: [], presets: [quieter], master: fromFile ? 55 : 80)
        new.title = title
        walk = new
        var played = 0
        print("  \(title), gains or network level x Master, by v0.9.4's own code after the bar:")
        new.looked = { index in
            guard index >= begins, let app, app.engine.isRunning else { return }
            let wanted = index < preset ? gain(90) * gain(55) : gain(40) * gain(30)
            var line: [String] = []
            for key in keys {
                let isLocal = key.hasPrefix("lc:"), id = String(key.dropFirst(isLocal ? 3 : 10))
                let ours: Double? = isLocal ? app.engine.renderers[id]?.gain : app.nativeAirPlay?.level[id].map { gain($0) * gain(app.nativeAirPlay?.master ?? 0) }
                let then: Double = isLocal ? new.before.gainNow(id) : gain(new.before.networkLevel(key)) * gain(new.before.master)
                line.append(String(format: "\(id) %.4f|%.4f", ours ?? -1, then))
                if abs((ours ?? -1) - wanted) > 1e-4 || abs(then - wanted) > 1e-4 {
                    reds.append(String(format: "\(title), step \(index - begins), \(steps[index].act.rawValue): \(id) at %.4f, %.4f in 0.9.4, not %.4f", ours ?? -1, then, wanted))
                }
            }
            played += 1
            print("    \(steps[index].act.rawValue): " + line.joined(separator: ", "))
        }
        for red in judged(new) { reds.append("\(title): \(red.title), \(red.detail)") }
        if played != moves.count + last.count - 4 { reds.append("the test itself: \(title): AudioSync plays after \(played) steps, not \(moves.count + last.count - 4)") }
    }
    return reds
}

/// What the gains' check has to turn red: the scenes above with Master the Mac's own volume, and each of the two causes with its name taken away.
func gainsNot094s() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let kept = (tally: gainTally, orders: louderOrders, played: louderIn)
    print("  Master the Mac's own volume, which has to be red:")
    SystemMaster.isOn = true
    let found = oldMaster()
    SystemMaster.isOn = false
    for red in found.prefix(12) { print("    red: " + red) }
    print("    \(found.count) reds, \(found.filter { $0.contains(gainNot094s) }.count) of them a gain at a look")
    if !found.contains(where: { $0.contains(gainNot094s) }) { reds.append("the test itself: Master as the Mac's own volume isn't red against v0.9.4's gains") }
    let opening = Opening(rows: ["lc:built-in": 90, "lc:usb": 90], zones: [KeptZone(id: "z1", members: ["lc:usb"], volume: 40)], presets: [], master: 55)
    let left: Scene = [(.start, 0, 0, 5), (.leave, 2, 0, 2)]
    let muted: Scene = [(.start, 0, 0, 5), (.mute, 0, 0, 1), (.quit, 0, 0, 1), (.launch, 0, 0, 2), (.start, 0, 0, 5), (.mute, 0, 0, 2)]
    let scenes: [(cause: KnownGain, steps: Scene)] = [(cause: .zoneEdit, steps: left), (cause: .unmute, steps: muted)]
    for one in scenes {
        for named in [true, false] {
            knownGains = Set(KnownGain.allCases)
            if !named { knownGains.remove(one.cause) }
            let new = scene(one.steps, 5)
            new.opening = opening
            walk = new
            let red = judged(new).first { $0.cause == gainNot094s }, looks = new.otherGains[one.cause] ?? 0
            print("  \(one.cause.rawValue), \(named ? "with its name" : "without it"): " + (red.map { "red, " + $0.detail } ?? "not red, \(looks) looks"))
            if named != (red == nil) || named && looks == 0 { reds.append("the test itself: \(one.cause.rawValue): \(red == nil ? "not " : "")red \(named ? "with" : "without") its name") }
        }
    }
    knownGains = Set(KnownGain.allCases)
    (gainTally, louderOrders, louderIn) = (kept.tally, kept.orders, kept.played)
    return reds
}

/// The USB speaker plays at 0.5, set there by the user, and stands at 0.9 for 0.05 s with nothing told, each step ending as in 0.9.4: red. And a scene
/// on again whose volume something else holds down: red at the first sample, after 10 s and at the end. Returns what isn't red.
func momentsAndValuesNotHis() -> [String] {
    var reds: [String] = []
    let new = scene([(.macVolume, 1, 0.3, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2), (.plug, 0, 1, 2), (.stop, 0, 0, 4)], 1)
    walk = new
    new.meddles = { _, index in
        guard index == 2 else { return }
        for (after, level) in [(0.5, 0.9), (0.55, 0.5)] {
            mac.clock.after(after) {
                guard let usb = mac.index(of: "usb") else { return }
                mac.outputs[usb].level[mac.outputs[usb].source] = level
            }
        }
    }
    let found = judged(new).first { $0.cause == louderWhilePlaying }
    print("  at 0.90 for 0.05 s while AudioSync plays at 0.50: " + (found.map { "red, " + $0.detail } ?? "not red"))
    if found == nil { reds.append("the test itself: a louder moment while AudioSync plays isn't red") }
    let held = onAgain(("usb", 1, 2), ("Stop, On", .stop, .on), fade: 0.2, start: 0.06, gap: 0.4, lowered: true)
    for name in ["at the first sample", "after 10 s", "at the END"] {
        let red = held.first { $0.contains(" \(name): ") && $0.contains(": not at ") }
        print("  a volume held at 0.40, then 0.70, \(name): " + (red.map { "red, " + $0 } ?? "not red"))
        if red == nil { reds.append("the test itself: a scene on again isn't red \(name)") }
    }
    return reds
}

/// Off, another volume within the 0.6 s its own one waits, and on again before they are over, while the start is refused once, takes as long
/// as an ordinary one or as after a wake: where the speaker stands from the Off on, and after a Stop. Returns what is red.
func onAgainWithinTheWait() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    // `on` is counted from the Off. 0.101 s, so none opens in the very moment the 0.6 s are over.
    let ways: [(start: Double?, on: Double)] = [(nil, 0.2), (0.06, 0.5), (0.06, 0.55), (0.06, 0.57), (0.101, 0.5), (0.101, 0.55), (0.101, 0.57), (1.5, 0.2), (1.5, 0.5)]
    var reds: [String] = []
    for (own, his) in [(0.7, 0.2), (0.2, 0.7)] {
        for way in ways {
            let refused = way.start == nil
            // With the Mac's speakers on too, Off is no Stop. A plug with nothing unplugged does nothing.
            let other: Scene = refused ? [(.on, 0, 0, 0.5)] : []
            let first: Scene = [(.macVolume, 1, own, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2), (.off, 2, 0, 0.1), (.macVolume, 1, his, way.on - 0.1)]
            let again: Scene = [(.on, 2, 0, 0.02), (.plug, 0, 1, 0.585 - way.on), (.plug, 0, 1, 0.6), (.plug, 0, 1, 4), (.stop, 0, 0, 4)]
            let steps: Scene = other + first + again
            let new = scene(steps, 1), off = other.count + 3, stop = steps.count - 1
            walk = new
            new.pace = (start: way.start ?? 1, fade: 0.19)
            let how: String = way.start.map { String(format: "its start takes %.2f s", $0) } ?? "refused once"
            new.title = String(format: "USB from %.2f, off, set to %.2f, on again %.2f s after the off, ", own, his, way.on) + how
            (new.watched, new.watchedOutput) = (off, "usb")
            if refused { new.meddles = { walk, index in if index == off + 1 { walk.isHeld("usb") } } }
            var plays = false
            new.looked = { index in if index == stop - 1 { plays = app?.engine.startedOutputUIDs.contains("usb") == true } }
            let found = judged(new)
            for red in found { reds.append("\(new.title ?? ""): \(red.title), \(red.detail)") }
            print("  " + (new.title ?? ""))
            let since = new.stepAt[off]
            print("    AudioSync: " + spells(new.heard, since: since, \.volume))
            print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
            let sound = new.heard.first { $0.ours > 0 && $0.at > since + way.on }
            let heardAt: String = sound.map { String(format: "%.3f s", $0.at - since) } ?? "never"
            if !plays { reds.append("the test itself: \(new.title ?? "") didn't play again") }
            if refused {
                let title = new.title ?? "", (named, red) = byTheLetGo(new, new.heard, "usb/0", since: since)
                for one in named { print("    apart by the let-go alone: \(one)" + new.endsAt("usb/0")) }
                if let red { reds.append("\(title): \(red)" + new.endsAt("usb/0")) }
                // The same with 0.9.4's volume left where it was has to be red.
                if let last = new.heard.last(where: { abs($0.volume - $0.volume094) > Walk.near }) {
                    let never = new.heard.map { now -> Walk.Heard in
                        var now = now
                        if now.at > last.at { now.volume094 = last.volume094 }
                        return now
                    }
                    let undone = byTheLetGo(new, never, "usb/0", since: since).red
                    print("    with 0.9.4's own put-back undone: \(undone ?? "not red")")
                    if undone == nil { reds.append("the test itself: \(title): not red where 0.9.4 never puts it back") }
                }
            }
            print("    AudioSync's sound there again: \(heardAt); the Stop: " + String(format: "%.3f s", new.stepAt[stop] - since))
            print(new.inBoth("usb/0"))
        }
    }
    return reds
}

/// Off, another volume, and on again, with 0.9.4's 0.6 s over while that start is under way: the speaker stays where the user set it, its own
/// volume is kept for later, and every way the start can end gives that back. Each volume and its time in AudioSync and in 0.9.4, to 2 ms.
/// Returns what is red.
func ownVolumeThroughAStart(setInItAlone: Bool = false) -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    typealias Levels = [(at: Double, level: Double)]
    struct Way {
        let name: String, own: Double, steps: Scene
        let ours: Levels, tag: Levels
        var start = 1.5, ends = OrderEngine.StartEnds.opens
        /// The Mac goes to sleep as this step ends.
        var sleeps: Int?
        /// The steps as which end the speaker plays.
        var plays: [Int] = []
        /// From the On until that start has opened or is over.
        var opening: (from: Double, to: Double)?
    }
    let look: Scene = [(.plug, 0, 1, 4)]
    func row(_ level: Double, at set: Double, on: Double, gap: Double) -> Scene { [(.off, 2, 0, set), (.macVolume, 1, level, on - set), (.on, 2, 0, gap)] }
    func power(_ level: Double, at set: Double, on: Double, gap: Double) -> Scene { [(.stop, 0, 0, set), (.macVolume, 1, level, on - set), (.start, 0, 0, gap)] }
    let stopAndStart: Scene = [(.stop, 0, 0, 4), (.start, 0, 0, 4)], killed: Scene = [(.kill, 0, 0, 2), (.launch, 0, 0, 2)]
    let set: Levels = [(0, 0.5), (0.1, 0.2)], tagsBack: Levels = [(0, 0.5), (0.1, 0.2), (0.6, 0.7)]
    var ways: [Way] = []
    // It opens after the 0.6 s, then a Stop and the next Start.
    for (start, on) in [(0.06, 0.55), (0.06, 0.57), (0.101, 0.55), (0.101, 0.57), (1.5, 0.2), (1.5, 0.5)] {
        let opens = on + start, stop = on + 4
        let ours: Levels = [(stop + 0.6, 0.7), (stop + 4 + start, 0.5)], tag: Levels = [(opens, 0.5), (stop + 0.6, 0.7), (stop + 4 + start, 0.5)]
        ways.append(Way(name: String(format: "set to 0.20, on again after %.2f s, open %.2f s later, a Stop, a Start", on, start), own: 0.7,
                        steps: row(0.2, at: 0.1, on: on, gap: 4) + stopAndStart, ours: set + ours, tag: tagsBack + tag, start: start, plays: [2, 4]))
    }
    let early: Levels = [(0, 0.5), (0.1, 0.2), (4.8, 0.7), (8.26, 0.5)]
    ways.append(Way(name: "set to 0.20, on again after 0.20 s, open before the 0.6 s are over, a Stop, a Start", own: 0.7,
                    steps: row(0.2, at: 0.1, on: 0.2, gap: 4) + stopAndStart, ours: early, tag: early, start: 0.06, plays: [2, 4]))
    let louderOurs: Levels = [(0, 0.5), (0.3, 0.9), (4.69, 0.7), (10, 0.5)]
    let louderTag: Levels = [(0, 0.5), (0.3, 0.9), (0.6, 0.7), (2, 0.5), (5.1, 0.7), (10, 0.5)]
    ways.append(Way(name: "set to 0.90, on again after 0.50 s, open 1.50 s later, a Stop, a Start", own: 0.7,
                    steps: row(0.9, at: 0.3, on: 0.5, gap: 4) + stopAndStart, ours: louderOurs, tag: louderTag, plays: [2, 4]))
    let quietOurs: Levels = [(0, 0.5), (0.1, 0.7), (0.19, 0.2), (2, 0.5), (4.69, 0.2), (10, 0.5)]
    let quietTag: Levels = [(0, 0.5), (0.1, 0.7), (0.6, 0.2), (2, 0.5), (5.1, 0.2), (10, 0.5)]
    ways.append(Way(name: "set to 0.70, on again after 0.50 s, open 1.50 s later, a Stop, a Start", own: 0.2,
                    steps: row(0.7, at: 0.1, on: 0.5, gap: 4) + stopAndStart, ours: quietOurs, tag: quietTag, plays: [2, 4]))
    let powerOurs: Levels = [(5.1, 0.7), (10, 0.2)], powerTag: Levels = [(2, 0.2), (5.1, 0.7), (10, 0.2)]
    ways.append(Way(name: "by the power switch, set to 0.20, on again after 0.50 s, open 1.50 s later, a Stop, a Start", own: 0.7,
                    steps: power(0.2, at: 0.1, on: 0.5, gap: 4) + stopAndStart, ours: set + powerOurs, tag: tagsBack + powerTag, plays: [2, 4]))

    // The other ends of that start.
    let opening: Scene = row(0.2, at: 0.1, on: 0.5, gap: 0.6)
    func ends(_ name: String, _ steps: Scene, back: Double?, _ how: OrderEngine.StartEnds = .opens, sleeps: Int? = nil, tag: Levels? = nil) {
        let ours: Levels = back.map { [(at: $0, level: 0.7)] } ?? []
        ways.append(Way(name: "set to 0.20, on again after 0.50 s, " + name, own: 0.7, steps: steps, ours: set + ours, tag: tag ?? tagsBack, ends: how, sleeps: sleeps))
    }
    let macOn: Scene = [(.on, 0, 0, 0.3), (.off, 2, 0, 4)]
    let stopped: Scene = [(.stop, 0, 0, 4)], off: Scene = [(.off, 2, 0, 4)], quit: Scene = [(.quit, 0, 0, 4)]
    ends("off again at 1.10 s, open at 2.00 s with the Mac's speakers alone", row(0.2, at: 0.1, on: 0.5, gap: 0.3) + macOn, back: 2.6)
    ends("its capture fails at 2.00 s (SyncEngine.swift:274)", opening + look, back: 2.6, .fails)
    ends("the Mac sleeps at 1.10 s (AppDelegate+AirPlay.swift:200)", opening + look, back: 1.7, sleeps: 2)
    ends("a Stop at 1.10 s", opening + stopped, back: 1.7)
    ends("off again at 1.10 s", opening + off, back: 1.7)
    ends("a quit at 1.10 s", opening + quit, back: 1.1)
    ends("killed at 1.10 s and opened again", opening + killed, back: nil)
    ends("killed at 0.55 s and opened again", row(0.2, at: 0.1, on: 0.5, gap: 0.05) + killed, back: nil, tag: set)
    let never: Scene = row(0.2, at: 0.1, on: 0.5, gap: 2.5), stub = "a capture that never answers, in this stand-in only, "
    ends(stub + "a Stop at 3.00 s", never + stopped, back: 3.6, .never)
    ends(stub + "off again at 3.00 s", never + off, back: 3.6, .never)
    ends(stub + "a quit at 3.00 s", never + quit, back: 3, .never)
    ends(stub + "killed at 3.00 s and opened again", never + killed, back: nil, .never)
    let powerOpening: Scene = power(0.2, at: 0.1, on: 0.5, gap: 0.6), powerNever: Scene = power(0.2, at: 0.1, on: 0.5, gap: 2.5)
    let backAt3: Levels = [(0, 0.5), (0.1, 0.2), (3.1, 0.7)], backSoon: Levels = [(0, 0.5), (0.1, 0.2), (2.55, 0.7)]
    let backAt5: Levels = [(0, 0.5), (0.1, 0.2), (5, 0.7)]
    ways.append(Way(name: "by the power switch, set to 0.20, on again after 0.50 s, killed at 1.10 s and opened again", own: 0.7,
                    steps: powerOpening + killed, ours: backAt3, tag: tagsBack))
    ways.append(Way(name: "by the power switch, set to 0.20, on again after 0.50 s, killed at 0.55 s and opened again", own: 0.7,
                    steps: power(0.2, at: 0.1, on: 0.5, gap: 0.05) + killed, ours: backSoon, tag: backSoon))
    ways.append(Way(name: "by the power switch, set to 0.20, on again after 0.50 s, " + stub + "killed at 3.00 s and opened again", own: 0.7,
                    steps: powerNever + killed, ours: backAt5, tag: tagsBack, ends: .never))
    let ninety: Levels = [(0, 0.5), (0.3, 0.9)], ninetyTag: Levels = [(0, 0.5), (0.3, 0.9), (0.6, 0.7)]
    ways.append(Way(name: "set to 0.90, on again after 0.50 s, killed at 1.10 s and opened again", own: 0.7,
                    steps: row(0.9, at: 0.3, on: 0.5, gap: 0.6) + killed, ours: ninety, tag: ninetyTag))
    // This one fails as the last fade ends, before the 0.6 s are over.
    ways.append(Way(name: "set to 0.20, on again after 0.15 s, the start that waited for the fade fails at 0.20 s (SyncEngine.swift:244)", own: 0.7,
                    steps: row(0.2, at: 0.1, on: 0.15, gap: 4), ours: tagsBack, tag: tagsBack, start: 0, ends: .fails))

    // Set while that start opens. 0.9.4's 0.6 s are over before, in an opening of 1.5 s, or after, in one of 0.3 s.
    if setInItAlone { ways = [] }
    func whileItOpens(_ name: String, own: Double, to level: Double, at set: Double, _ end: Scene, start: Double, _ how: OrderEngine.StartEnds = .opens,
                      ours: Levels, tag: Levels, plays: [Int] = [], over: Double? = nil) {
        let first: Scene = [(.off, 2, 0, 0.2), (.on, 2, 0, set - 0.2)]
        let what = String(format: "on again after 0.20 s, set to %.2f after %.2f s, ", level, set)
        ways.append(Way(name: what + name, own: own, steps: first + end, ours: ours, tag: tag, start: start, ends: how, plays: plays,
                        opening: (from: 0.2, to: over ?? 0.2 + start)))
    }
    for (own, level) in [(0.7, 0.3), (0.2, 0.7)] {
        let lower = own < 0.5
        let longStop: Scene = [(.macVolume, 1, level, 0.2), (.stop, 0, 0, 4)], shortStop: Scene = [(.macVolume, 1, level, 0.05), (.stop, 0, 0, 4)]
        let fails: Scene = [(.macVolume, 1, level, 4)]
        let longPlays: Scene = [(.macVolume, 1, level, 3.7), (.stop, 0, 0, 4)], shortPlays: Scene = [(.macVolume, 1, level, 3.15), (.stop, 0, 0, 4)]
        // The lower own volume is back at the fade's end, and what is set after it stays.
        let quiet: Levels = [(0, 0.5), (0.19, own), (1, level)], quietSoon: Levels = [(0, 0.5), (0.19, own), (0.35, level)]
        func long(_ back: Double) -> Levels { lower ? quiet : [(0, 0.5), (1, level), (back, own)] }
        func short(_ back: Double) -> Levels { [(0, 0.5), (0.35, level), (back, own)] }
        let tag: Levels = [(0, 0.5), (0.6, own), (1, level)]
        whileItOpens("a Stop at 1.20 s, 1.50 s to open", own: own, to: level, at: 1, longStop, start: 1.5, ours: long(1.8), tag: tag, over: 1.2)
        whileItOpens("the start fails at 1.50 s", own: own, to: level, at: 1, fails, start: 1.3, .fails, ours: long(2.1), tag: tag)
        whileItOpens("open at 1.70 s, a Stop at 4.70 s", own: own, to: level, at: 1, longPlays, start: 1.5, ours: long(5.3), tag: tag, plays: [2])
        whileItOpens("a Stop at 0.40 s, 0.30 s to open", own: own, to: level, at: 0.35, shortStop, start: 0.3,
                     ours: lower ? quietSoon : short(0.6), tag: short(0.6), over: 0.4)
        whileItOpens("the start fails at 0.50 s", own: own, to: level, at: 0.35, fails, start: 0.3, .fails,
                     ours: lower ? quietSoon : short(0.6), tag: short(0.6))
        whileItOpens("open at 0.50 s, a Stop at 3.50 s", own: own, to: level, at: 0.35, shortPlays, start: 0.3,
                     ours: lower ? quietSoon : short(4.1), tag: short(4.1), plays: [2])
        // Set just after that start has opened.
        let playing: Levels = [(0, 0.5), (0.55, level), (4.15, own)], playingLower: Levels = [(0, 0.5), (0.19, own), (0.5, 0.5), (0.55, level), (3.74, own)]
        let thenStop: Scene = [(.macVolume, 1, level, 3), (.stop, 0, 0, 4)]
        whileItOpens("open at 0.50 s, a Stop at 3.55 s", own: own, to: level, at: 0.55, thenStop, start: 0.3,
                     ours: lower ? playingLower : playing, tag: playing, plays: [2])
    }

    var reds: [String] = []
    for way in ways {
        let first: Scene = [(.macVolume, 1, way.own, 0.5), (.on, 2, 0, 4), (.macVolume, 1, 0.5, 2)]
        let new = scene(first + way.steps, 1), title = String(format: "USB from %.2f, off, ", way.own) + way.name
        walk = new
        new.pace = (start: way.start, fade: 0.19)
        new.title = title
        // v0.9.4's own program knows no such start.
        new.untaped = way.ends != .opens || way.sleeps != nil
        new.meddles = { _, index in
            // The start before the Off opens in any case.
            if index == first.count - 1 { app?.engine.startEnds = way.ends }
            if index - first.count == way.sleeps {
                app?.engine.sleeps()
                app?.refreshStreamingViews()
            }
        }
        (new.watched, new.watchedOutput) = (first.count, "usb")
        var played: Set<Int> = []
        new.looked = { index in if app?.engine.startedOutputUIDs.contains("usb") == true { played.insert(index - first.count) } }
        for red in judged(new) { reds.append("\(title): \(red.title), \(red.detail)") }
        let since = new.stepAt[first.count]
        print("  " + title)
        print("    AudioSync: " + spells(new.heard, since: since, \.volume))
        print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
        if let opening = way.opening {
            func stands(_ all: Levels) -> String {
                let before = all.last { $0.at <= opening.from + 0.002 }, since = all.filter { $0.at > opening.from + 0.002 && $0.at < opening.to - 0.002 }
                return ([before].compactMap { $0 } + since).map { String(format: "%.2f from %.3f s", $0.level, max($0.at, opening.from)) }.joined(separator: ", ")
            }
            print(String(format: "    while it opens, %.2f s to %.2f s: ", opening.from, opening.to) + "AudioSync " + stands(changes(new.heard, since: since, \.volume))
                + "; 0.9.4 " + stands(changes(new.heard, since: since, \.volume094)))
        }
        for name in new.allowances { print("    allowed: \(name)") }
        for step in way.plays where !played.contains(step) { reds.append("the test itself: \(title) doesn't play as step \(step) ends") }
        for (who, levels, wanted) in [("AudioSync", changes(new.heard, since: since, \.volume), way.ours),
                                      ("0.9.4", changes(new.heard, since: since, \.volume094), way.tag)] {
            let same = levels.count == wanted.count
                && zip(levels, wanted).allSatisfy { abs($0.at - $1.at) <= 0.002 && abs($0.level - $1.level) <= Walk.near }
            if !same {
                let words = wanted.map { String(format: "%.3f s %.2f", $0.at, $0.level) }.joined(separator: ", ")
                reds.append("\(title): \(who) isn't at " + words)
            }
        }
    }
    print("  \(ways.count) starts with the 0.6 s over in them or their controls played")
    return reds
}

/// AudioSync's own restarts with the Mac's speakers on: every volume there from the restart on, in AudioSync and in 0.9.4, and when the Mac's
/// own sound plays there. Returns the scenes that didn't play and those whose volume differs from 0.9.4's, but for a lower own one back at
/// the last fade's end, 0.9.4's still at the user's.
func restarted() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = [], count = 0
    print("  restarts: every fade lasts 0.05 s and a restart opens at once, where a Mac's main thread waits for both; a refused try")
    print("    fails at once; the list changes as the old tap goes, 0.06 s after the end. By hand: the Mac's own sound is silent while the engine's")
    print("    stand-in runs and plays from the end of its fade on, as when the whole system was captured")
    let ways: [(name: String, wait: Double, refused: Int)] = [
        ("the source changes", 0, 0), ("its app quits, on again after 1 s", 1, 0), ("its app quits, on again after 1 s and two refused tries", 1, 2),
    ]
    let held = 14
    for (own, his) in [(0.7, 0.3), (0.3, 0.7)] {
        for way in ways {
            var changes: [(name: String, steps: Scene)] = [("nothing changed", [(.restart, way.refused, way.wait, 4)])]
            changes.append(("set to 0.50 after 0.4 s", [(.restart, way.refused, way.wait, 0.4), (.macVolume, 0, 0.5, 4)]))
            if way.wait > 0 { changes.append(("set to 0.50 after 0.98 s", [(.restart, way.refused, way.wait, 0.98), (.macVolume, 0, 0.5, 4)])) }
            for (name, key) in [("the lower key held", Step.Act.keyDown), ("the louder key held", Step.Act.keyUp)] {
                let keys: Scene = Array(repeating: (act: key, pick: 0, value: 0, gap: 0.08), count: held)
                let start: Scene = [(.restart, way.refused, way.wait, 0.23)], rest: Scene = [(.plug, 0, 1, 4)]
                changes.append((name + " from 0.23 s to 1.27 s", start + keys + rest))
            }
            for change in changes {
                let first: Scene = [(.macVolume, 0, own, 0.5), (.on, 0, 0, 4), (.macVolume, 0, his, 2)], stop: Scene = [(.stop, 0, 0, 4)]
                let steps: Scene = first + change.steps + stop
                let new = scene(steps, 1)
                walk = new
                new.pace = (start: 0.06, fade: 0.05)
                (new.watched, new.watchedOutput) = (first.count, "built-in")
                new.title = String(format: "the Mac's speakers from %.2f, set to %.2f, ", own, his) + way.name + ", " + change.name
                var plays = false
                new.looked = { index in if index == steps.count - 2 { plays = app?.engine.startedOutputUIDs.contains("built-in") == true } }
                _ = new.run()
                let since = new.stepAt[first.count], stopped = new.stepAt[steps.count - 1] - since
                print("  " + (new.title ?? "") + String(format: "; the Stop at %.3f s", stopped))
                print("    AudioSync: " + spells(new.heard, since: since, \.volume))
                print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
                var sounds: [String] = [], was = false
                for now in new.heard where (now.mac > 0) != was {
                    was = now.mac > 0
                    sounds.append(String(format: was ? "from %.3f s" : "to %.3f s", now.at - since))
                }
                print("    the Mac's own sound there: " + (sounds.isEmpty ? "never" : sounds.joined(separator: " ")))
                count += 1
                if !plays { reds.append("the test itself: \(new.title ?? "") didn't play again") }
                let apart = new.heard.first { abs($0.volume - $0.volume094) > Walk.near && $0.at < since + stopped }
                let end: Double = since + stopped, played: Double = new.heard.last { $0.at < end }?.volume094 ?? -1
                func afterStop(_ now: Walk.Heard) -> Bool {
                    if now.at < end || abs(now.volume - now.volume094) <= Walk.near { return false }
                    let ownBack: Bool = own < his && abs(now.volume - own) <= Walk.near
                    let waits: Bool = abs(now.volume094 - played) <= Walk.near && now.at < end + 0.6
                    return !(ownBack && waits)
                }
                if let apart {
                    reds.append((new.title ?? "") + String(format: ": %.2f, %.2f in 0.9.4, %.3f s", apart.volume, apart.volume094, apart.at - since))
                } else if let other = new.heard.first(where: { afterStop($0) }) {
                    reds.append((new.title ?? "") + String(format: ": %.2f, %.2f in 0.9.4 after the Stop", other.volume, other.volume094))
                } else if let last = new.heard.last, abs(last.volume - last.volume094) > Walk.near {
                    reds.append((new.title ?? "") + String(format: ": ends at %.2f, %.2f in 0.9.4", last.volume, last.volume094))
                }
            }
        }
    }
    print("  \(count) restarts played")
    return reds
}

/// The headset is pulled just before a Start, so it plays with no own volume read, and AudioSync stops. Back and started again, or killed,
/// within 0.6 s of that Stop: every volume there from that Stop on, and where it ends. Returns what isn't as in 0.9.4.
func pulledBeforeAStart() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    for (own, his) in [(0.7, 0.3), (0.3, 0.7)] {
        let first: Scene = [(.macVolume, 2, own, 0.5), (.on, 0, 0, 0.5), (.on, 3, 0, 4), (.macVolume, 2, his, 2), (.stop, 0, 0, 4)]
        // The app looks at the outputs again 0.3 s after the pull.
        let pulled: Scene = [(.unplug, 0, 0, 0.02), (.start, 0, 0, 0.13), (.stop, 0, 0, 0.08)]
        let again: Scene = [(.plug, 0, 1, 0.02), (.start, 0, 0, 4)], stop: Scene = [(.stop, 0, 0, 4)]
        let killed: Scene = [(.kill, 0, 0, 2), (.launch, 0, 0, 2), (.plug, 0, 1, 2), (.start, 0, 0, 4)]
        var ways: [(name: String, steps: Scene)] = [("back and started again", again + stop)]
        for level in [0.1, 0.9] {
            let set: Scene = [(.macVolume, 2, level, 2)]
            ways.append((name: String(format: "back and started again, set to %.2f", level), steps: again + set + stop))
        }
        ways.append((name: "killed, opened, back and started", steps: killed + stop))
        for way in ways {
            let steps: Scene = first + pulled + way.steps, new = scene(steps, 1), at = first.count + 2
            walk = new
            new.pace = (start: 0.06, fade: 0.05)
            (new.watched, new.watchedOutput) = (at, "bluetooth")
            new.title = String(format: "headphones from %.2f, set to %.2f, a Stop, pulled, a Start, a Stop, ", own, his) + way.name
            var pulledPlays = false, plays = false
            new.looked = { index in
                if index == at - 1 {
                    let memory = new.before.memory
                    pulledPlays = memory.playing.contains("bluetooth") && memory.found["bluetooth"] == nil && memory.left["bluetooth"] != nil
                }
                if index == steps.count - 2 { plays = app?.engine.startedOutputUIDs.contains("bluetooth") == true }
            }
            let found = judged(new), since = new.stepAt[at]
            print("  " + (new.title ?? ""))
            print("    AudioSync: " + spells(new.heard, since: since, \.volume))
            print("    0.9.4:     " + spells(new.heard, since: since, \.volume094))
            guard pulledPlays, plays, let all = new.moments["bluetooth/0"], let end = all.last,
                  let last = all.last(where: { $0.key / 2 == steps.count - 2 }) else {
                reds.append("the test itself: \(new.title ?? "") didn't play")
                continue
            }
            print(String(format: "    plays at %.2f, %.2f in 0.9.4; ends at %.2f, %.2f in 0.9.4; set to %.2f last", last.now, last.then, end.now, end.then, end.his))
            for red in found { reds.append("\(new.title ?? ""): \(red.title), \(red.detail)") }
            for (when, moment) in [("plays", last), ("ends", end)] where abs(moment.now - moment.then) > Walk.near {
                reds.append((new.title ?? "") + String(format: ": \(when) at %.2f, %.2f in 0.9.4", moment.now, moment.then))
            }
        }
    }
    return reds
}

/// Random order `seed` as it is played.
func drawn(_ seed: UInt64) -> Order {
    var order = Order(seed: seed)
    order.othersTurnIt = true
    for index in order.steps.indices where order.steps[index].act == .macVolume {
        var dice = Dice(order.steps[index].seed ^ 0x51DE)
        if dice.below(4) == 0 { order.steps[index].act = .slider }
    }
    return order
}

/// The user changes the Mac's speakers' volume `after` s after a Stop and starts AudioSync again: where they end, in AudioSync and by v0.9.4's
/// functions. First two random orders, with every write, then the plain scenes, each with the change moved through 0.7 s.
struct AfterStop {
    let name: String, order: Order, stop: Int, change: Int
    /// Whether the own volume is the lower one, so it goes back at the fade's end.
    let lower: Bool
    /// Where both end, by how many of his changes come after the own volume is back.
    let ends: [Double?]
    var pace: (start: Double, fade: Double)?
    struct End {
        let now: Double, then: Double, his: Double, change: Double, faded: Double?, plays: Bool, walk: Walk
    }
    /// Only the change moves, every later act keeps its distance; nil plays it as drawn.
    func played(_ after: Double?, traced: Bool = false, title: String? = nil) -> End {
        var order = self.order
        if let after {
            let between: Double = order.steps[stop..<change - 1].reduce(0) { $0 + $1.gap }
            order.steps[change - 1].gap = max(0, after - between)
        }
        let new = Walk(order), last = order.steps.count - 1
        walk = new
        new.pace = pace
        (new.title, new.untaped) = (title, title == nil)
        (new.watched, new.watchedOutput) = (0, "built-in")
        var plays = false
        new.looked = { index in
            if index == stop - 1 { new.traced = traced }
            if index == last { plays = app?.engine.startedOutputUIDs.contains("built-in") == true }
        }
        _ = new.run()
        let end = new.moments["built-in/0"]?.last, stopped = new.stepAt[stop]
        let faded: Double? = new.fadesEnded["built-in/0"]?.first { $0.at >= stopped }.map { $0.at - stopped }
        return End(now: end?.now ?? -1, then: end?.then ?? -1, his: end?.his ?? -1, change: new.stepAt[change] - stopped, faded: faded,
                   plays: plays, walk: new)
    }
    /// What isn't as it has to be: 0.9.4's own volume is back 0.6 s after the Stop, a lower one of AudioSync's at this very fade's end.
    func wrong(_ end: End) -> [String] {
        let what = name + String(format: ", the change %.3f s after the Stop", end.change)
        guard end.plays, let faded = end.faded else { return ["the test itself: \(what) doesn't play at the end or has no fade"] }
        let stopped = end.walk.stepAt[stop], acts: Set<Step.Act> = [.keyUp, .keyDown, .macVolume]
        let changes: [Double] = order.steps.indices.filter { $0 >= change && acts.contains(order.steps[$0].act) }.map { end.walk.stepAt[$0] - stopped }
        var reds: [String] = []
        for (who, level, back) in [("AudioSync", end.now, lower ? faded : 0.6), ("0.9.4", end.then, 0.6)] {
            // In the very moment it goes back, either may come first.
            if changes.contains(where: { abs($0 - back) < 0.005 }) { continue }
            let after = changes.filter { $0 > back }.count
            guard ends.indices.contains(after), let wanted = ends[after] else {
                reds.append("the test itself: \(what): no end is known for \(after) changes after it")
                continue
            }
            if abs(level - wanted) > Walk.near { reds.append(what + String(format: ": \(who) ends at %.4f, not %.4f", level, wanted)) }
        }
        return reds
    }
    /// Where both end with the change 0 to 700 ms after the Stop, 20 ms apart. Returns what is red.
    func swept() -> [String] {
        var ours: [(from: Int, to: Int, end: Double)] = [], tag: [(from: Int, to: Int, end: Double)] = [], reds: [String] = []
        func add(_ ends: inout [(from: Int, to: Int, end: Double)], _ ms: Int, _ end: Double) {
            if let last = ends.last, abs(last.end - end) <= Walk.near { ends[ends.count - 1].to = ms } else { ends.append((from: ms, to: ms, end: end)) }
        }
        var faded: Double?
        for ms in stride(from: 0, through: 700, by: 20) {
            let end = played(Double(ms) / 1000)
            add(&ours, ms, end.now)
            add(&tag, ms, end.then)
            faded = end.faded ?? faded
            reds += wrong(end)
        }
        func text(_ ends: [(from: Int, to: Int, end: Double)]) -> String {
            ends.map { "\($0.from) to \($0.to) ms ends " + String(format: "%.4f", $0.end) }.joined(separator: ", ")
        }
        let fade: String = faded.map { String(format: "%.0f ms after the Stop", $0 * 1000) } ?? "never, nothing held"
        print("    the change moved, the fade's end " + fade)
        print("      AudioSync: " + text(ours))
        print("      0.9.4:     " + text(tag))
        return Array(reds.prefix(3))
    }
}
func changedAfterStop() -> [String] {
    var reds: [String] = []
    let traced = given["ORDERS_SCENES"] == "window"
    print("  by hand: how long a fade lasts, from 0.02 to 0.5 s in the orders and fixed in the scenes, and how long a start takes")
    let two: [(seed: UInt64, stop: Int, change: Int, ends: [Double?])] = [(24540, 27, 28, [0.81, 0.05, 0.81]), (21029, 33, 35, [nil, 0.415, 0.82])]
    for (seed, stop, change, ends) in two {
        let order = drawn(seed), name = "seed \(seed)"
        guard order.steps[stop].act == .stop, [.keyUp, .keyDown].contains(order.steps[change].act) else {
            reds.append("the test itself: \(name) isn't the order it was")
            continue
        }
        let one = AfterStop(name: name, order: order, stop: stop, change: change, lower: true, ends: ends)
        print("  \(name) as drawn, from the Stop on")
        let first = one.played(nil, traced: traced)
        print("  \(name), every volume the user set on the Mac's speakers:")
        for set in first.walk.ports["built-in/0"]?.set ?? [] {
            print(String(format: "      %8.3f s  %.4f, ", set.at - 1000, set.level) + (set.held ? "AudioSync plays there" : "AudioSync doesn't play there"))
        }
        print("    AudioSync: " + spells(first.walk.heard, since: 1000, \.volume))
        print("    0.9.4:     " + spells(first.walk.heard, since: 1000, \.volume094))
        print("  \(name) with the \(order.steps[change].act.rawValue) 0.7 s after the Stop")
        let second = one.played(0.7, traced: traced)
        for (what, end) in [("as drawn", first), ("moved", second)] {
            print(String(format: "  \(name) \(what), the change %.3f s after the Stop: ends at %.4f, %.4f in 0.9.4, set to %.4f last",
                         end.change, end.now, end.then, end.his))
            reds += one.wrong(end)
        }
        let same = abs(second.then - first.now) <= Walk.near
        print("  \(name): 0.9.4 with the change moved ends \(same ? "as AudioSync does as drawn: the family" : "ELSEWHERE: NOT THE FAMILY")")
        if !same { reds.append("\(name) isn't the family") }
        reds += one.swept()
    }
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    for (own, his) in [(0.7, 0.3), (0.3, 0.7)] {
        let down: [Double?] = [his - 0.0625, own - 0.0625], up: [Double?] = [his + 0.0625, own + 0.0625]
        let downUp: [Double?] = [his, own + 0.0625, his], upDown: [Double?] = [his, own - 0.0625, his]
        let changes: [(name: String, steps: Scene, ends: [Double?])] = [
            ("one key down", [(.keyDown, 0, 0, 1)], down), ("one key up", [(.keyUp, 0, 0, 1)], up),
            ("a key down, a key up 0.3 s later", [(.keyDown, 0, 0, 0.3), (.keyUp, 0, 0, 1)], downUp),
            ("a key up, a key down 0.3 s later", [(.keyUp, 0, 0, 0.3), (.keyDown, 0, 0, 1)], upDown),
            ("set to 0.45", [(.macVolume, 0, 0.45, 1)], [0.45, 0.45]),
            (String(format: "set to %.2f", own), [(.macVolume, 0, own, 1)], [own, his]),
        ]
        for change in changes {
            let first: Scene = [(.macVolume, 0, own, 0.5), (.on, 0, 0, 4), (.macVolume, 0, his, 2), (.stop, 0, 0, 0.4)], start: Scene = [(.start, 0, 0, 4)]
            let steps: Scene = first + change.steps + start
            let name = String(format: "the Mac's speakers from %.2f, set to %.2f while AudioSync plays, a Stop, ", own, his) + change.name
            print("  \(name), a Start 1 s after that")
            for fade in [0.19, 0.05] {
                let one = AfterStop(name: name, order: scene(steps, 1).order, stop: 3, change: 4, lower: own < his,
                                    ends: change.ends, pace: (start: 0.06, fade: fade))
                if fade == 0.19 {
                    let end = one.played(nil, title: name + ", a Start 1 s after that"), since = end.walk.stepAt[3]
                    let after = end.walk.heard.filter { $0.at >= since }
                    print("    the change 0.4 s after the Stop, from the Stop on, AudioSync: " + spells(after, since: since, \.volume))
                    print("                                                     0.9.4:     " + spells(after, since: since, \.volume094))
                    print(String(format: "    ends at %.4f, %.4f in 0.9.4, set to %.4f last", end.now, end.then, end.his))
                    reds += one.wrong(end)
                }
                reds += one.swept()
            }
        }
    }
    return reds
}

/// The Mac sleeps and wakes with the USB speaker back at once, right after a Stop or while it plays: only prints where it stands after each
/// act in AudioSync and in 0.9.4. No start is opening at the sleep, and no media key follows the wake.
func printWakes() {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    print("  sleep and wake, only printed. The real Mac hasn't these moments: the sleep takes no time and nothing runs between its notice and the wake,")
    print("    where a Mac goes on for a while after the notice, so a fade may be over by then; the USB speaker is gone and back in the very moment of the")
    print("    wake, where a Mac lists it again some time before or after; and every start opens after 0.01 s, every fade lasts 0.19 s")
    let ways: [(name: String, stops: Bool, gap: Double, pick: Int)] = [
        ("a Stop, a sleep and a wake within its fade", true, 0.05, 2), ("a Stop, a sleep and a wake 0.11 s after its fade", true, 0.3, 2),
        ("a sleep and a wake while it plays, a Stop", false, 0, 2), ("a sleep and a wake while it plays and stays listed, a Stop", false, 0, 0),
    ]
    for (own, his) in [(0.7, 0.3), (0.3, 0.7)] {
        for way in ways {
            let first: Scene = [(.macVolume, 1, own, 0.5), (.on, 2, 0, 4), (.macVolume, 1, his, 2)]
            let stopped: Scene = [(.stop, 0, 0, way.gap), (.wake, way.pick, 0, 4)]
            let playing: Scene = [(.wake, way.pick, 0, 4), (.stop, 0, 0, 4)]
            let steps: Scene = first + (way.stops ? stopped : playing)
            let new = scene(steps, 1)
            walk = new
            new.pace = (start: 0.01, fade: 0.19)
            new.title = String(format: "only printed: USB from %.2f, set to %.2f, ", own, his) + way.name
            var fading: [String] = []
            new.looked = { index in if app?.engine.stopping != nil { fading.append(steps[index].act.rawValue) } }
            _ = new.run()
            let still: String = fading.isEmpty ? "" : ", the fade still on at the end of: " + fading.joined(separator: ", ")
            print("  " + (new.title ?? "") + still)
            print(new.inBoth("usb/0"))
            print("    usb/0: " + new.standsApart("usb/0"))
        }
    }
}

/// Headphones away at the Start and plugged in at 0.48, then set to 0.04: a Stop puts 0.48 back in both versions, for wired
/// and Bluetooth ones. Returns what is red.
func pluggedInAfterStart() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    let ways: [(uid: String, steps: Scene)] = [
        ("headphones", [(.on, 0, 0, 4), (.jack, 0, 0.5, 1), (.macVolume, 3, 0.48, 1), (.on, 1, 0, 4), (.stop, 0, 0, 4), (.jack, 0, 0, 1), (.start, 0, 0, 4),
                        (.jack, 0, 0.5, 4), (.macVolume, 3, 0.045, 2), (.stop, 0, 0, 4)]),
        ("bluetooth", [(.on, 0, 0, 4), (.plug, 0, 1, 1), (.macVolume, 2, 0.48, 1), (.on, 3, 0, 4), (.stop, 0, 0, 4), (.unplug, 0, 0, 1), (.start, 0, 0, 4),
                       (.plug, 0, 1, 4), (.macVolume, 2, 0.045, 2), (.stop, 0, 0, 4)]),
    ]
    for way in ways {
        let new = scene(way.steps, 1)
        walk = new
        var line: [String] = []
        new.looked = { index in
            guard index >= 6 else { return }
            let output = mac.output(way.uid), now = output?.position ?? -1, then = new.before.level[way.uid + "/0"] ?? -1
            line.append(String(format: "\(way.steps[index].act.rawValue) %.2f (%.2f)", now, then) + (output?.listed == true ? "" : " away"))
            if output?.listed != (index > 6) { reds.append("the test itself: \(way.uid) away at the wrong step") }
            let expected = index == 8 ? 0.04 : 0.48
            for level in [now, then] where abs(level - expected) > Walk.near {
                reds.append("\(way.uid) plugged in after the Start: \(now), \(then) in 0.9.4, not \(expected), after \(way.steps[index].act.rawValue)")
            }
            if index == 8, app?.engine.renderers[way.uid] == nil { reds.append("the test itself: AudioSync doesn't play on \(way.uid)") }
        }
        for red in judged(new) { reds.append("\(way.uid) plugged in after the Start: \(red.title), \(red.detail)") }
        print("  \(way.uid) plugged in after the Start (0.9.4's): " + line.joined(separator: ", "))
    }
    return reds
}

/// The Bluetooth speaker unplugged right after Stop, as written order 10026 has it, and 1.0 s after: with that, both versions
/// end equal. Returns what is red.
func unpluggedNearStop() -> [String] {
    var reds: [String] = []
    for after in [nil, 1.0] {
        var order = Order.unpluggedAfterStop(10026)
        if let after { order.steps[2].gap = after }
        print(String(format: "  TRACE of written order 10026, unplugged %.2f s after Stop", order.steps[2].gap))
        show(order)
        let now = mac.output("bluetooth")?.position ?? -1, then = walk.before.level["bluetooth/0"] ?? -1
        print(String(format: "  it ends at %.2f, %.2f in 0.9.4", now, then))
        if after != nil, abs(now - then) > Walk.near {
            reds.append(String(format: "unplugged 1.0 s after Stop: ends at %.2f, %.2f in 0.9.4", now, then))
        }
    }
    return reds
}

let given = Foundation.ProcessInfo.processInfo.environment
if let seed = given["ORDERS_TRACE"].flatMap({ UInt64($0) }), seed > 1 {
    print("  TRACE of seed \(seed), every step")
    show(drawn(seed))
    for output in mac.outputs where output.hasVolume {
        for set in walk.ports[output.port]?.set ?? [] {
            print(String(format: "  %8.3f s  \(output.port) set to %.4f by the user, ", set.at - 1000, set.level) + (set.held ? "AudioSync plays there" : "AudioSync doesn't play there"))
        }
        print("  \(output.port)" + walk.endsAt(output.port))
    }
    exit(0)
}
if given["ORDERS_TRACE"] != nil {
    let whole = Order(seed: 17001).steps.prefix(37).map { (act: $0.act, pick: $0.pick) }
    trace(17001, whole)
    trace(17001, whole, keyAfter: 1)
    trace(17001, [(.on, 38), (.jack, 240), (.preset, 2), (.macVolume, 195), (.kill, 378), (.on, 20), (.row, 250), (.stop, 919), (.jack, 227)])
    trace(17001, [(.on, 38), (.jack, 240), (.preset, 2), (.macVolume, 195), (.kill, 378), (.on, 20), (.row, 250), (.stop, 919), (.jack, 227)], keyAfter: 1)
    trace(9296, [(.on, 987), (.launch, 981), (.plugElsewhere, 83), (.on, 258), (.macVolume, 1), (.stop, 252), (.start, 649), (.stop, 705), (.on, 166), (.off, 346), (.preset, 208)])
    trace(8609, [(.preset, 520), (.macVolume, 454), (.stop, 187), (.leave, 25), (.unplug, 261), (.start, 37), (.plug, 911), (.on, 211)])
    trace(11904, [(.on, 522), (.plugElsewhere, 344), (.macVolume, 557), (.stop, 972), (.start, 401), (.stop, 225), (.preset, 201), (.quit, 911)])
    trace(11609, [(.preset, 37), (.plugElsewhere, 199), (.on, 942), (.macVolume, 517), (.quit, 311), (.on, 909), (.kill, 454), (.on, 490), (.quit, 644)])
    trace(17800, [(.on, 891), (.stop, 219), (.join, 735), (.unplug, 246), (.on, 461), (.master, 751), (.plug, 989), (.macVolume, 582), (.kill, 942), (.join, 434)])
    trace(18314, [(.on, 946), (.plugElsewhere, 946), (.unplug, 539), (.row, 145), (.plug, 846), (.macVolume, 543), (.off, 938)])
    trace(10205, [(.preset, 799), (.macVolume, 609), (.unplug, 188), (.stop, 264), (.plug, 499)])
    trace(16149, [(.on, 307), (.macVolume, 654), (.start, 375), (.macVolume, 902), (.unplug, 105), (.stop, 758), (.plugElsewhere, 447), (.plug, 222)])
    trace(22809, [(.preset, 31), (.plugElsewhere, 375), (.defaultOutput, 509), (.macVolume, 345), (.stop, 32), (.on, 10), (.kill, 327), (.start, 601)])
    trace(22833, [(.on, 960), (.plug, 268), (.stop, 12), (.macVolume, 383), (.on, 957), (.macVolume, 876), (.stop, 679), (.keyUp, 309), (.networkBack, 965)])
    trace(21504, [(.plugElsewhere, 246), (.preset, 474), (.plugElsewhere, 406), (.unplug, 173), (.networkBack, 637), (.plug, 174), (.stop, 741)])
    exit(0)
}
let orders = given["ORDERS"].flatMap { Int($0) } ?? 200
let firstSeed = given["ORDERS_SEED"].flatMap { UInt64($0) } ?? 1
let lastSeed: UInt64 = firstSeed + UInt64(orders) - 1
/// The orders job 2 puts in one bucket: how far an output stands from 0.9.4 there, the most of an order.
struct Bucket {
    var orders = 0, louder = 0, quieter = 0, above = 0, aboveCame = 0
    var up = (by: 0.0, line: "none"), down = (by: 0.0, line: "none"), most = (by: 0.0, line: "none")
    mutating func add(_ seed: UInt64, _ all: [String: [Walk.Moment]]) {
        guard !all.isEmpty else { return }
        orders += 1
        let moments = all.sorted { $0.key < $1.key }.flatMap { port, moments in moments.map { (port: port, moment: $0) } }
        if moments.contains(where: { $0.moment.now > $0.moment.then }) { louder += 1 }
        if moments.contains(where: { $0.moment.now < $0.moment.then }) { quieter += 1 }
        func over(_ moment: Walk.Moment, _ his: Double) -> Bool { moment.now > max(moment.then, his) + Walk.near }
        if moments.contains(where: { over($0.moment, $0.moment.his) }) { above += 1 }
        if moments.contains(where: { over($0.moment, $0.moment.came ?? $0.moment.his) }) { aboveCame += 1 }
        for (port, moment) in moments {
            let by = moment.now - moment.then
            let line = String(format: "%.4f, seed \(seed), step \(moment.key / 2), %.2f s: \(port) at %.4f, %.4f in 0.9.4, set to %.4f last",
                              abs(by), moment.at - 1000, moment.now, moment.then, moment.his)
            if by > up.by { up = (by, line) }
            if by < down.by { down = (by, line) }
            if over(moment, moment.his), by > most.by { most = (by, line) }
        }
    }
    func printed(_ name: String) {
        print("  \(name): \(orders) orders, louder than 0.9.4 at a step in \(louder), quieter at a step in \(quieter), "
            + "louder than the last level the user set too in \(above), than the one it came back at since in \(aboveCame)")
        print("    the most above 0.9.4: \(up.line)")
        print("    the most below 0.9.4: \(down.line)")
        print("    the most above 0.9.4 of those above the last level the user set: \(most.line)")
    }
}
var equalOrders = 0, startOrders = 0, later = Bucket(), onlyLetGo = Bucket(), offModel = 0, briefly = 0, letGoes = 0
var wrongReds = Array(repeating: (one: 0, two: 0), count: Rule.wrong.count)
var returns = 0, returnsAsBefore = 0, returnsAt: [String: Int] = [:]
var louderBy: [String: Int] = [:], louderNoName = 0, goneOrders = (all: 0, equal: 0, later: 0, onlyLetGo: 0, red: 0)
var perRule: [String: Int] = [:], causes: [String: (count: Int, order: Order)] = [:], allowed: [String: Int] = [:]
let written = [Order.unpluggedAfterStop, Order.ownRowWhilePlayingOn, Order.unpluggedAndQuit, Order.keyAfterStop,
               Order.anotherPortAfterStop]
var allReds: [String] = []
if given["ORDERS_SCENES"] == "values" {
    allReds += onAgainAtHis()
} else if given["ORDERS_SCENES"] == "proofs" {
    allReds += shiftedDraw() + louderThanBothOrders() + ownByAChange()
    allReds += gainsNot094s() + momentsAndValuesNotHis()
} else if given["ORDERS_SCENES"] == "restarts" {
    allReds += onAgainWithinTheWait() + restarted()
} else if given["ORDERS_SCENES"] == "window" {
    allReds += changedAfterStop()
} else if given["ORDERS_SCENES"] == "starting" {
    allReds += ownVolumeThroughAStart() + onAgainWithinTheWait()
} else if given["ORDERS_SCENES"] == "opening" {
    allReds += ownVolumeThroughAStart(setInItAlone: true)
} else if given["ORDERS_SCENES"] == "pulled" {
    allReds += pulledBeforeAStart()
} else if given["ORDERS_SCENES"] != "none" {
    allReds += setAroundStop() + killedAfterStop() + keyBeforeStart() + putBackAfterASet() + wrongLevelIsFound() + onceLouder()
    allReds += orderedBefore() + pluggedInAfterStart() + startRightAfterStop() + setBeforeAQuickStart() + lowerBeforeTheOwnSound()
    allReds += unreadAsTheFadeEnds() + playedAgainAfterAnUnplug() + onAgainWithinTheWait()
    allReds += ownVolumeThroughAStart() + restarted()
    allReds += shiftedDraw() + louderThanBothOrders() + offAfterTheDefaultMoves() + againRightAfterAStop() + firstSpeakerAndLostCapture()
    allReds += ownByAChange() + oldMaster()
    printWakes()
    allReds += changedAfterStop()
    allReds += unpluggedNearStop() + pulledBeforeAStart()
    allReds += outputChosenAndPlayed() + keyWhileASpeakerComesUp() + updateFrom094()
    let carry = louderIn[.ownByAChange] ?? [], begin = ["USB from 0.40, 0.83 as it stops", "USB one key step lower at the Stop", "USB, order 14600"]
    if carry.count != begin.count || !begin.allSatisfy({ one in carry.contains { $0.hasPrefix(one) } }) {
        allReds.append("the test itself: other scenes than the three give back a change made between the two let-goes: \(carry.sorted())")
    }
}
let sceneReds = Array(Set(allReds)).sorted()
for red in sceneReds { print("  ✗ in a scene, \(red)") }
if ["1", "values", "proofs", "restarts", "window", "pulled", "starting", "opening"].contains(given["ORDERS_SCENES"]) {
    printHeld()
    print(sceneReds.isEmpty ? "SCENES PASSED" : "\(sceneReds.count) RED(S) IN THE SCENES")
    exit(sceneReds.isEmpty ? 0 : 1)
}
for number in 0..<(orders + 100) {
    let seed = firstSeed + UInt64(number)
    let order = number < orders ? drawn(seed) : written[(number - orders) % 5](seed)
    let reds = play(order)
    for names in walk.cameBack {
        returns += 1
        if !names.isEmpty { returnsAsBefore += 1 }
        for name in names { returnsAt[name, default: 0] += 1 }
    }
    if reds.contains(where: { $0.rule == "D" || $0.rule == "E" }) {
        louderNoName += 1
    } else if let most = walk.louder.max(by: { $0.value < $1.value }) {
        louderBy[most.key, default: 0] += 1
    }
    if walk.goesAway {
        goneOrders.all += 1
        if reds.contains(where: { $0.rule == "D" }) {
            goneOrders.red += 1
        } else if !walk.onlyLetGo.isEmpty {
            goneOrders.onlyLetGo += 1
        } else if walk.later.isEmpty {
            goneOrders.equal += 1
        } else {
            goneOrders.later += 1
        }
    }
    if !walk.letGoes.isEmpty { letGoes += 1 }
    if !walk.offModel.isEmpty { offModel += 1 }
    if !walk.inAStart.isEmpty { startOrders += 1 } else if !walk.isApart { equalOrders += 1 }
    for (port, moments) in walk.inAStart.sorted(by: { $0.key < $1.key }) {
        guard let most = moments.max(by: { abs($0.now - $0.tag) < abs($1.now - $1.tag) }) else { continue }
        print("  apart from 0.9.4 by a put-back left out in a start, \(most.now > most.tag ? "louder" : "quieter"): "
            + String(format: "seed \(seed), step \(most.key / 2), %.2f s: \(port) at %.4f, %.4f in 0.9.4, set to %.4f last", most.at - 1000, most.now, most.tag, most.his) + walk.endsAt(port))
    }
    later.add(seed, walk.later)
    onlyLetGo.add(seed, walk.onlyLetGo)
    for port in walk.later.keys.sorted() { print("  half a second later: seed \(seed), " + walk.laterLine(port, walk.later[port] ?? [])) }
    if walk.brief.contains(where: { one in !one.streaming && one.red.port.map { walk.later[$0] != nil || walk.onlyLetGo[$0] != nil } ?? false }) { briefly += 1 }
    for index in Rule.wrong.indices {
        if walk.wrongOffModel.contains(index) { wrongReds[index].one += 1 }
        if walk.wrongHarm.contains(index) { wrongReds[index].two += 1 }
    }
    for (port, moments) in walk.onlyLetGo.sorted(by: { $0.key < $1.key }) {
        guard let most = moments.max(by: { abs($0.now - $0.then) < abs($1.now - $1.then) }) else { continue }
        print("  apart from 0.9.4 by the let-go alone, \(most.now > most.then ? "louder" : "quieter"): "
            + String(format: "seed \(seed), step \(most.key / 2), %.2f s: \(port) at %.4f, %.4f in 0.9.4, set to %.4f last", most.at - 1000, most.now, most.then, most.his))
        print("    " + walk.laterLine(port, moments))
    }
    for red in reds { print("  red: seed \(seed), \(red.title), \(red.detail)") }
    for rule in Set(reds.map(\.rule)) { perRule[rule, default: 0] += 1 }
    for title in Set(reds.map(\.title)) { causes[title, default: (count: 0, order: order)].count += 1 }
    for name in walk.named { allowed[name, default: 0] += 1 }
}
print("  \(orders) orders of 40 steps\(oneJack ? ", the speakers and the jack one output," : "") from seed \(firstSeed) to \(lastSeed) and 100 written ones; red in A \(perRule["A"] ?? 0), B \(perRule["B"] ?? 0), "
    + "C \(perRule["C"] ?? 0), D \(perRule["D"] ?? 0), E \(perRule["E"] ?? 0), the test itself \(perRule["test"] ?? 0)")
print("  \(returns) outputs with a volume came back, \(returnsAsBefore) of them at one they had before in the order: "
    + returnsAt.sorted { $0.key < $1.key }.map { "\($0.value) \($0.key)" }.joined(separator: ", "))
for (name, count) in allowed.sorted(by: { $0.value > $1.value }) { print("  allowed, in \(count) orders: \(name)") }
print("  starts refused with the volume unreadable, scenes and replays among them: \(refusals)")
print("  orders in which an output goes away: \(goneOrders.all), as in 0.9.4 at every step \(goneOrders.equal), as it does half a second later "
    + "\(goneOrders.later), by the let-go alone \(goneOrders.onlyLetGo), red \(goneOrders.red)")
print("  job 1, AudioSync's volumes and what it stores against \(Rule.letsGo.rawValue), at every step "
    + "(an own volume at least 0.001 lower than the reading goes, an equal one waits): red in \(offModel) of \(orders + 100) orders")
print("  job 2, against 0.9.4 as it is on the same order: as in 0.9.4 at every step in \(equalOrders); a let-go at a fade's end in \(letGoes)")
print("    0.9.4 put an own volume back while a start was under way, AudioSync didn't and stands exactly where 0.9.4 would without that, in \(startOrders) orders")
later.printed("  apart, and 0.9.4 does the same half a second later")
onlyLetGo.printed("  apart by the let-go alone")
print("    apart outputs louder for a moment between two steps, AudioSync stopped, in \(briefly) orders")
print("    half a second later: 0.9.4's own let-go runs once before the next act, by the test's clock; its 0.6 s stay as they are")
for (rule, red) in zip(Rule.wrong, wrongReds) {
    print("  a wrong rule, \(rule.rawValue): red in job 1 in \(red.one) orders, in job 2 in \(red.two)")
}
print("  orders with a row, a Master or a moment louder than 0.9.4: \(louderNoName + louderBy.values.reduce(0, +)), red \(louderNoName)")
for (name, count) in louderBy.sorted(by: { $0.value > $1.value }) { print("  louder, in \(count) orders by its loudest: \(name)") }
for (title, cause) in causes.sorted(by: { $0.value.count > $1.value.count }) {
    print("  ✗ in \(cause.count) orders, \(title)")
    guard let short = shrunk(cause.order, title) else {
        print("      seed \(cause.order.seed): not red when played again")
        continue
    }
    print("      seed \(cause.order.seed), \(short.order.steps.count) steps, \(short.red.detail)")
    for step in short.order.steps { print("      \(step)") }
    if ["D", "E"].contains(short.red.rule) { show(short.order) }
}
printHeld()
print(causes.isEmpty && sceneReds.isEmpty ? "ORDERS PASSED" : "\(causes.count) CAUSE(S), \(sceneReds.count) in the scenes")
exit(causes.isEmpty && sceneReds.isEmpty ? 0 : 1)
