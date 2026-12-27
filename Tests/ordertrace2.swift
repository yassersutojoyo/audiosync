// Random orders of what the user does on the Mac, played through the app's own level decisions: `Tests/run-tests.sh`
// copies those functions out of the app's sources, and this file stands in for Core Audio, the engine and the network.
import AppKit
import CAudioSyncCore
import CoreAudio
import Foundation

// MARK: Time

final class Clock {
    private(set) var now = 1000.0
    private var waiting: [(due: Double, number: Int, run: () -> Void)] = []
    private var number = 0
    func after(_ seconds: Double, _ run: @escaping () -> Void) {
        number += 1
        waiting.append((due: now + max(0, seconds), number: number, run: run))
    }
    func clear() { waiting = [] }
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
    func told(_ device: AudioDeviceID) { listeners[device]?.values.forEach { $0() } }

    /// How loud full scale is there.
    func loudness(_ uid: String) -> Double {
        guard let output = output(uid), output.listed else { return 0 }
        guard output.hasVolume else { return 1 }
        return output.muted ? 0 : Mac.loudness(at: output.position)
    }
    static func loudness(at position: Double) -> Double { position <= 0 ? 0 : pow(10, -64 * (1 - position) / 20) }
}

var mac = Mac()

final class MacVolumes {
    func isSettable(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Bool {
        mac.index(on: device).map { mac.outputs[$0].hasVolume } == true && control.element == kAudioObjectPropertyElementMain
    }
    func read(_ device: AudioDeviceID, _ control: DeviceVolumeControl) -> Double? {
        guard isSettable(device, control), let index = mac.index(on: device) else { return nil }
        if control.part == .volume { return mac.outputs[index].position }
        return mac.outputs[index].muted ? 1 : 0
    }
    func write(_ device: AudioDeviceID, _ control: DeviceVolumeControl, _ value: Double) -> OSStatus {
        guard isSettable(device, control), let index = mac.index(on: device) else { return OSStatus(kAudioHardwareBadDeviceError) }
        if control.part == .volume {
            mac.outputs[index].level[mac.outputs[index].source] = value
            mac.wrote(mac.outputs[index].uid, value)
        } else {
            mac.outputs[index].muted = value > 0.5
        }
        mac.told(device)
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
        mac.outputs.filter(\.listed).map { AudioDevices.Device(id: $0.id, name: $0.name, uid: $0.uid, transport: $0.transport) }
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
    var tapOpen = false, tapSilent = false
    var onOutputGone: (String, OutputLoss) -> Void = { _, _ in }
    var onOutputStarted: () -> Void = {}
    var onSourceSilenced: () -> Void = {}
    private var number = 0
    private var stopping: (number: Int, finish: () -> Void)?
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

    func start(_ started: @escaping () -> Void) {
        starting += 1
        isStarting = true
        open(starting, after: mac.dice.between(0.05, 0.5), started)
    }
    private func open(_ mine: Int, after seconds: Double, _ started: @escaping () -> Void) {
        mac.clock.after(seconds) { [weak self] in
            guard let self, self.isStarting, self.starting == mine else { return }
            // A start waits for the fades of the stop before it.
            guard self.stopping == nil else { return self.open(mine, after: 0.05, started) }
            self.isStarting = false
            self.isRunning = true
            self.tapOpen = true
            self.tapSilent = self.silencesSource
            started()
        }
    }
    func stop(putBackVolumes: @escaping () -> Void = {}) {
        guard isRunning else {
            isStarting = false
            return
        }
        isRunning = false
        stops += 1
        number += 1
        let mine = number
        leaving += renderers.map { Leaving(uid: $0.key, number: mine, gain: $0.value.gain) }
        renderers = [:]
        let finish: () -> Void = { [weak self] in
            guard let self, self.stopping?.number == mine else { return }
            self.stopping = nil
            self.leaving = []
            putBackVolumes()
            self.tapOpen = false
        }
        stopping = (number: mine, finish: finish)
        mac.clock.after(mac.dice.between(0.02, 0.5), finish)
    }
    func finishStopping() {
        stopping?.finish()
        leaving = []
    }
    func attachOutput(uid: String, device: AudioObjectID, delayMs: Double, gain: Double) throws {
        number += 1
        let mine = number
        renderers[uid] = Renderer(device: device, gain: gain, number: mine)
        mac.clock.after(mac.dice.between(0.02, 0.4)) { [weak self] in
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
            mac.clock.after(mac.dice.between(0.02, 0.5)) { [weak self] in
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
            func asyncAfter(deadline: VTime, execute run: @escaping () -> Void) { mac.clock.after(deadline.after, run) }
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
            arrive(id, after: mac.dice.between(0.3, 2))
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
            mac.clock.after(mac.dice.between(0.01, 0.1)) { completion(mine, 0) }
            mac.clock.after(mac.dice.between(0.3, 1.5)) { [weak self] in
                guard let self, self.live, self.attempt == mine else { return }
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
            mac.clock.after(mac.dice.between(0.02, 0.3)) { [weak self] in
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
            mac.clock.after(mac.dice.between(0.1, 1)) { [weak self] in
                self?.receiver(.appeared(NativeReceiver(id: id, name: id, model: "", availability: .available, reason: nil, hints: [])))
            }
        }
        mac.clock.after(mac.dice.between(0.1, 1)) { [weak self] in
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
        engine.start { [weak self] in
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
        }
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
        walk.before.followDeviceVolumes(self)
        _ = followDeviceVolumes()
    }

    /// As performQuitSteps, 867 to 905.
    func quit() {
        castSender = nil
        stopEngine(.quitting)
        engine.finishStopping()
        putBackLocalVolumes(localVolumeMemory.unsettled)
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
        if engine.isRunning { walk.before.followLocalVolumes(self, listing: devices) }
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
    func scheduleStallRetry(atS: Double) {}
    func outputRefused(_ uid: String, _ refusal: String, busy: Bool, nowS: Double) {}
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
        case on, off, unplug, plug, plugElsewhere, defaultOutput, jack
        case networkAway, networkBack
        case savePreset, preset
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
    /// What the user set there while its last fade-out ran.
    var inFade: Double?
    /// What the user set there before AudioSync put its own volume back, with the output on: both versions take it for the
    /// volume it plays at. And when.
    var tail: Double?
    var tailAt = 0.0
    /// That volume, once the output plays at it, until it is held against 0.9.4's; and whether the user set another one since.
    var kept: Double?
    var keptOverNewer = false
    /// The level the user gave it last while the Mac itself played there, and whether a volume key did since both versions
    /// last stood at the same volume.
    var givenWhileMacPlays: Double?
    var keyWhileMacPlays = false
    /// AudioSync wrote another volume than its own there since it last stopped.
    var written = false
    /// Nothing written and at its own volume when AudioSync stopped there, so what the user sets from then on stays.
    var unchanged = false
    /// AudioSync's memory never read its volume before it started there.
    var unread = false
    var held = false
    /// A kill, or a quit while it was unplugged, left it at the level it played at.
    var owed = false
    var owedByQuit = false
    /// The level the user set last, or it was found at first, and when; and when AudioSync last started on it.
    var last: Double
    var setAt = 0.0, startedAt = 0.0
    var session = 0
    /// Unplugged while AudioSync played there: back in the same session is no new start.
    var away = false
    /// The moments behind AudioSync's memory of its volume since it last stood where it belongs, for a red's cause.
    var notes: Set<String> = []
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

/// Tag v0.9.4's LocalVolumeMemory, as it stands there.
struct MemoryOf094: Equatable {
    static let putBackAfterS = 0.6
    private(set) var remembered: [String: Double]
    private(set) var found: [String: Double]
    private(set) var left: [String: Double]
    private(set) var playing: Set<String> = []

    init(remembered: [String: Double] = [:], found: [String: Double] = [:], left: [String: Double] = [:]) {
        self.remembered = remembered
        self.found = found
        self.left = left
    }

    mutating func switchedOn(_ uid: String, current: Double?) -> Double? {
        guard !playing.contains(uid) else { return nil }
        playing.insert(uid)
        guard let current else { return nil }
        if found[uid] == nil { found[uid] = current }
        guard let level = remembered[uid], let was = left[uid], abs(was - current) < 0.001 else {
            remembered[uid] = current
            return nil
        }
        return abs(level - current) < 0.001 ? nil : level
    }

    mutating func refused(_ uid: String) {
        found[uid] = nil
    }

    mutating func reported(_ uid: String, level: Double) {
        guard playing.contains(uid), found[uid] != nil else { return }
        remembered[uid] = level
    }

    mutating func chosen(_ uid: String, level: Double) {
        remembered[uid] = level
    }

    mutating func switchedOff(_ uid: String) -> Double? {
        guard playing.remove(uid) != nil else { return nil }
        left[uid] = found[uid]
        return found.removeValue(forKey: uid)
    }

    mutating func recover(current: [String: Double]) -> [String: Double] {
        var back: [String: Double] = [:]
        for (uid, level) in found where !playing.contains(uid) {
            guard let now = current[uid] else { continue }
            found[uid] = nil
            if let kept = remembered[uid], abs(kept - now) < 0.001 {
                back[uid] = level
                left[uid] = level
            } else {
                left[uid] = now
                remembered[uid] = now
            }
        }
        return back
    }
}

/// Version 0.9.4's volumes of the Mac's outputs, with the same rows and zones as set by the user: tag v0.9.4's
/// AppDelegate+DeviceVolume.swift on this Mac's outputs, called where this version calls its own, and S429's keys.
final class Before {
    var level: [String: Double] = [:]
    var memory = MemoryOf094()
    var master = 100.0
    var unmute = Unmute()
    /// An own volume a zone edit changed since, as it was.
    var own: [String: Double] = [:]
    private var followed: [String: AudioDeviceID] = [:]
    private func read(_ device: AudioDeviceID) -> Double? {
        mac.index(on: device).flatMap { mac.outputs[$0].hasVolume ? level[mac.outputs[$0].port] : nil }
    }
    @discardableResult
    private func write(_ device: AudioDeviceID, _ new: Double) -> Bool {
        guard read(device) != nil, let index = mac.index(on: device) else { return false }
        level[mac.outputs[index].port] = new
        walk.trace("0.9.4 HAS \(mac.outputs[index].uid) \(new)")
        return true
    }

    /// The user set a volume in macOS; the listener's word reaches the memory on the main thread's next turn.
    func set(_ uid: String, _ new: Double) {
        guard let device = mac.output(uid)?.id, write(device, new) else { return }
        mac.clock.after(0) { [weak self] in
            guard let self, self.followed[uid] == device, let now = self.read(device) else { return }
            self.memory.reported(uid, level: now)
        }
    }
    func followDeviceVolumes(_ app: AppDelegate) {
        let listed = app.localOrder.compactMap { app.localDevices[$0] }
        followed = DeviceVolumes.wanted(enabled: app.enabledLocal, listed: listed)
        followLocalVolumes(app, listing: listed)
    }
    func followLocalVolumes(_ app: AppDelegate, listing: [AudioDevices.Device]) {
        let outputs = playing(app, listing)
        for (uid, device) in outputs.sorted(by: { $0.key < $1.key }) where !memory.playing.contains(uid) {
            guard let level = memory.switchedOn(uid, current: read(device)) else { continue }
            if !write(device, level) { memory.refused(uid) }
        }
        let stopped = memory.playing.subtracting(outputs.keys).filter { app.localDevices[$0] != nil }
        guard !stopped.isEmpty else { return }
        mac.clock.after(MemoryOf094.putBackAfterS) { [weak self, weak app] in
            guard let self, let app else { return }
            let still = self.playing(app, app.localOrder.compactMap { app.localDevices[$0] })
            self.putBack(app, stopped.subtracting(still.keys))
        }
    }
    private func playing(_ app: AppDelegate, _ listing: [AudioDevices.Device]) -> [String: AudioDeviceID] {
        guard app.engine.isRunning else { return [:] }
        return DeviceVolumes.wanted(enabled: app.attachableLocal(nowS: mac.clock.now), listed: listing)
    }
    func putBack(_ app: AppDelegate, _ uids: Set<String>) {
        for uid in uids.sorted() {
            guard let device = app.localDevices[uid], let level = memory.switchedOff(uid) else { continue }
            if !write(device.id, level), let port = mac.output(uid)?.port {
                walk.volumeWhy[port] = "0.9.4 loses an output's own volume when it is unplugged while AudioSync plays there"
            }
        }
    }
    func ended() {
        memory = MemoryOf094(remembered: memory.remembered, found: memory.found, left: memory.left)
        followed = [:]
    }
    func relaunched() {
        var current: [String: Double] = [:]
        for output in mac.outputs where output.listed { current[output.uid] = read(output.id) }
        for (uid, back) in memory.recover(current: current) {
            if let device = mac.output(uid)?.id { write(device, back) }
        }
        unmute = Unmute()
        if master != 100 { unmute.moved(master) }
    }
    func setMaster(_ level: Double) {
        let new = level.rounded() == 0 ? 0 : level
        if new != master { unmute.moved(new) }
        master = new
    }
}

struct Red {
    let rule: String, cause: String, detail: String
    let step: Int
    var title: String { rule + ": " + cause }
    /// Where, and at which level, a volume stands that 0.9.4 leaves lower.
    var port: String?
    var level = 0.0
}

func gain(_ position: Double) -> Double { pow(max(0, min(position, 100)) / 100, 3) }
func dB(_ ratio: Double) -> String { ratio.isFinite ? String(format: "%.1f dB over", 20 * log10(ratio)) : "where it should be silent" }

final class Walk {
    static let airPlay = ["kitchen", "hall"]
    static let cast = "den"
    static let speakers = ["built-in", "headphones", "usb", "bluetooth", "hdmi", "kitchen", "hall", "den"]
    static let inFade = "set within 0.65 s of its switch-off"
    /// It stays: AudioSync then remembers one side's volume for the other.
    static let jackHeld = "the headphone jack changed while AudioSync held its volume"
    static let afterAway = "set after a launch without it, which followed a kill"
    static let afterQuit = "set after a launch without it, which followed a quit while it was unplugged"
    static let unplugged = "unplugged while it played"
    static let onReturn = "set after it was plugged back in, before its own volume was back"
    /// How far a volume may be off, after a write and its reading.
    static let near = 0.0015

    let order: Order
    var values: [String: Any] = [:]
    var away: Set<String> = []
    var castLevel = 0.4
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
    let before = Before()
    /// Why Master, or an output's volume, can differ from 0.9.4's.
    var masterWhy: String?
    var volumeWhy: [String: String] = [:]

    /// The USB speaker's UID now, and the one it had while the app hasn't taken the new one for it yet.
    var usb = "usb", usbBefore: String?
    private var usbCount = 1
    private var step = 0
    private(set) var reds: [Red] = []
    private(set) var named: Set<String> = []
    private var acting = false, stopsSeen = 0, sessionSpeaker = false, wasSilent = false, sessionSeen = false
    private var fadesUntil: [String: Double] = [:]
    private var sessions = 0, wasRunning = false
    /// The gains before the step under way: a volume may be written before the last of its levels is set.
    private var gainsBefore: [String: Double] = [:]
    private var killedOn: Set<String> = []
    /// When the Multi-Output Device last became the default, and where both sounds have played since: from when, how long
    /// and by how many dB louder than the Mac's alone.
    private var multiAt = -1.0
    /// For a scene: when each step came and when the Mac's own sound went silent; from step `watched` on, how loud every
    /// output got, and the Mac's volume and Master right after that step and at the end.
    var watched: Int?
    private(set) var stepAt: [Double] = []
    private(set) var silentAt: Double?
    private(set) var loudest: [String: Double] = [:]
    private(set) var stood: [(volume: Double, master: Double)] = []
    private var both: [String: (since: Double, lasted: Double?, dB: Double)] = [:]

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
        for key in Set(old.flatMap(\.members)).union(zones.flatMap(\.members)) {
            let from = old.first { $0.members.contains(key) }, to = zones.first { $0.members.contains(key) }
            guard from?.id != to?.id else { continue }
            if let volume = ownOf(key) {
                if before.own[key] == nil { before.own[key] = volume }
                own[key] = Walk.kept(volume, from: from?.volume ?? 100, to: to?.volume ?? 100)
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
        before.own[now] = before.own.removeValue(forKey: was)
        for z in zones.indices { zones[z].members = zones[z].members.map { $0 == was ? now : $0 } }
        for p in presets.indices {
            for m in presets[p].members.indices where presets[p].members[m].key == was { presets[p].members[m].key = now }
        }
        if let left = ports[old + "/0"], var port = ports[usb + "/0"] {
            // Only one no louder than the new port's follows; the port starts at its own otherwise.
            if let play = left.tail ?? left.play, play <= port.idle + Walk.near {
                (port.play, port.tail, port.tailAt) = (left.play, left.tail, left.tailAt)
                port.leftAt = port.idle
                volumeWhy[usb + "/0"] = "the volume it played at follows it to another port"
            }
            port.notes.insert("plugged into another port")
            ports[usb + "/0"] = port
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
                port.inFade = nil
                let memory = app?.localVolumeMemory
                port.unread = memory?.playing.contains(output.uid) == true && memory?.found[output.uid] == nil
                if let tail = port.tail, abs(tail - output.position) < Walk.near { keep(tail, &port) }
                if !port.away || port.session != sessions { port.startedAt = mac.clock.now }
                (port.session, port.away) = (sessions, false)
            } else {
                judgeKept(output, &port)
                port.unchanged = !port.written && abs((port.play ?? port.idle) - port.idle) < Walk.near
                port.written = false
                port.leftAt = port.idle
                fadesUntil[output.port] = mac.clock.now + 0.65
            }
            ports[output.port] = port
        }
    }

    /// AudioSync plays at `level`, which the user set just after a switch-off.
    private func keep(_ level: Double, _ port: inout Port) {
        port.tail = nil
        guard abs((port.play ?? port.idle) - level) > Walk.near else { return }
        (port.play, port.kept, port.keptOverNewer) = (level, level, port.setAt > port.tailAt)
    }
    /// Such a volume stands only where 0.9.4 plays at the same one, or louder.
    private func judgeKept(_ output: Mac.Output, _ port: inout Port) {
        guard let level = port.kept else { return }
        port.kept = nil
        let then = before.level[output.port] ?? -1
        let name = "a volume " + Walk.inFade + (port.keptOverNewer ? ", and another set since," : "") + " is the one it plays at next"
        if abs(then - level) < Walk.near {
            count(name + ", the same as in 0.9.4")
        } else if level < then {
            count(name + ", quieter than in 0.9.4")
        } else {
            red("A", name + notes(port) + ", not in 0.9.4", "\(output.uid) at \(level), \(then) in 0.9.4")
        }
    }

    func userSet(_ uid: String, _ level: Double) { userSet(uid, level, then: level) }
    /// `then`: what the same act sets in 0.9.4, nil when nothing there.
    func userSet(_ uid: String, _ level: Double, then: Double?) {
        guard let index = mac.index(of: uid), mac.outputs[index].listed, mac.outputs[index].hasVolume else { return }
        let output = mac.outputs[index]
        if abs(output.position - level) > 0.001, var port = ports[output.port] {
            if port.held {
                judgeKept(output, &port)
                port.play = level
            } else {
                port.idle = level
                if port.owed, app != nil { port.notes.insert(port.owedByQuit ? Walk.afterQuit : Walk.afterAway) }
                port.owed = false
                if before.memory.playing.contains(uid) { volumeWhy[output.port] = "set while the Mac plays on, which 0.9.4 takes for AudioSync's level" }
                if (fadesUntil[output.port] ?? 0) > mac.clock.now {
                    port.inFade = level
                    if !port.unchanged {
                        if app?.enabledLocal.contains(uid) == true { (port.tail, port.tailAt) = (level, mac.clock.now) }
                        port.notes.insert(Walk.inFade)
                    }
                } else if app?.localVolumeMemory.playing.contains(uid) == true, !rendering().contains(uid) {
                    port.inFade = level
                    if app?.enabledLocal.contains(uid) == true { (port.tail, port.tailAt) = (level, mac.clock.now) }
                    port.notes.insert(Walk.onReturn)
                    port.notes.remove(Walk.unplugged)
                }
            }
            ports[output.port] = port
        }
        ports[output.port]?.last = level
        ports[output.port]?.setAt = mac.clock.now
        if originalOn.contains(uid) { ports[output.port]?.givenWhileMacPlays = level }
        if let then { before.set(uid, then) }
        mac.outputs[index].level[output.source] = level
        if level > 0 { mac.outputs[index].muted = false }
        mac.told(output.id)
    }

    // MARK: Checks

    func red(_ rule: String, _ cause: String, _ detail: @autoclosure () -> String) {
        let title = rule + ": " + cause
        guard !reds.contains(where: { $0.title == title }) else { return }
        if tracing { print("      RED \(title)") }
        reds.append(Red(rule: rule, cause: cause, detail: String(format: "%.2f s: ", mac.clock.now - 1000) + detail(), step: step))
    }
    func count(_ name: String) { named.insert(name) }
    private func notes(_ port: Port?) -> String {
        guard let port, !port.notes.isEmpty else { return "" }
        return " (" + port.notes.sorted().joined(separator: ", ") + ")"
    }

    /// Counts what follows from a volume set before AudioSync put the output's own back, unless it ends louder than in 0.9.4.
    private func fromPutBack(_ output: Mac.Output, over: Bool) -> Bool {
        guard let notes = ports[output.port]?.notes,
              let note = [Walk.inFade, Walk.onReturn].first(where: { notes.contains($0) }) else { return false }
        if !over {
            count("a volume " + note + " is overwritten, no louder than in 0.9.4")
        } else if (fadesUntil[output.port] ?? 0) > mac.clock.now {
            count("a volume " + note + " is overwritten, up to 0.65 s sooner than in 0.9.4")
        } else {
            return false
        }
        return true
    }
    private func overBefore(_ output: Mac.Output, _ level: Double) -> Bool { level > (before.level[output.port] ?? 0) + Walk.near }

    /// How loud 0.9.4 would play there now.
    func loudnessBefore(_ uid: String) -> Double {
        guard let output = mac.output(uid), output.listed, !output.muted else { return 0 }
        let device = output.hasVolume ? Mac.loudness(at: before.level[output.port] ?? 0) : 1
        let isDefault = uid == mac.defaultUID || mac.listedDefault?.parts.contains(uid) == true
        let original = isDefault && !(app?.engine.tapOpen ?? false) ? device : 0
        guard app?.engine.renderers[uid] != nil || app?.engine.leaving.contains(where: { $0.uid == uid }) == true else { return original }
        let key = "lc:" + uid
        return max(original, device * gain(before.own[key] ?? ownOf(key) ?? 0) * gain(zoneOf(key)) * gain(before.master))
    }
    private func against(_ uid: String, _ now: Double) -> String { now <= loudnessBefore(uid) * 1.001 ? ", as loud in 0.9.4" : ", not in 0.9.4" }

    /// The app wrote a volume.
    private func wrote(_ uid: String, _ level: Double) {
        follow()
        guard let output = mac.output(uid), var port = ports[output.port] else { return }
        if abs(level - port.idle) > Walk.near, app?.localVolumeMemory.playing.contains(uid) == true { ports[output.port]?.written = true }
        port.written = ports[output.port]?.written ?? false
        if abs(level - port.idle) > Walk.near, let tail = port.tail, abs(level - tail) < Walk.near {
            keep(tail, &port)
            ports[output.port] = port
        }
        if abs(level - port.idle) > Walk.near, abs(level - (port.play ?? port.idle)) > Walk.near,
           !fromPutBack(output, over: overBefore(output, level)) {
            red("A", "a volume written that was never set or found there" + notes(port),
                "\(uid) to \(level), found at \(port.idle), played at \(port.play ?? -1)")
        }
        loudness(at: "a volume write")
        trace("WROTE \(uid) \(level)")
    }

    private func loudness(at moment: String) {
        let engine = app?.engine
        for output in mac.outputs where output.listed && !output.muted {
            let device = mac.loudness(output.uid)
            let port = ports[output.port]
            let allowedPlay = output.hasVolume ? Mac.loudness(at: port?.play ?? port?.idle ?? 0) : 1
            if let renderer = engine?.renderers[output.uid], renderer.device == output.id {
                let allowed = allowedPlay * max(localGain(output.uid), acting ? gainsBefore[output.uid] ?? 0 : 0)
                let heard = device * renderer.gain
                if heard > allowed * 1.001 + 1e-9, !fromPutBack(output, over: heard > loudnessBefore(output.uid) * 1.001) {
                    red("B", "AudioSync's sound over the level set" + notes(port) + against(output.uid, heard),
                        "\(output.uid) \(dB(heard / allowed)) at \(moment)")
                }
            }
            for fading in engine?.leaving ?? [] where fading.uid == output.uid {
                let allowed = max(allowedPlay, port?.inFade.map { Mac.loudness(at: $0) } ?? 0) * fading.gain
                let heard = device * fading.gain
                if heard > allowed * 1.001 + 1e-9, !fromPutBack(output, over: heard > loudnessBefore(output.uid) * 1.001) {
                    red("B", "a fade-out over the level set" + notes(port) + against(output.uid, heard),
                        "\(output.uid) \(dB(heard / allowed)) at \(moment)")
                }
            }
            if originalOn.contains(output.uid), let port, output.hasVolume, device > Mac.loudness(at: port.idle) * 1.001 + 1e-9 {
                if port.owed {
                    count("after a kill or a quit while unplugged, the Mac's sound at the volume AudioSync played at until the next launch")
                } else if !fromPutBack(output, over: device > loudnessBefore(output.uid) * 1.001) {
                    let late = (fadesUntil[output.port] ?? 0) > mac.clock.now ? "before its volume is put back" : "with its volume not put back"
                    red("B", "the Mac's own sound over the level set, " + late + notes(port) + against(output.uid, device),
                        "\(output.uid) \(dB(device / Mac.loudness(at: port.idle))) at \(moment)")
                }
            }
        }
    }

    private func check() {
        follow()
        if let app { checkApp(app) }
        loudness(at: "rest")
        watch()
        trace("")
    }
    private var traced = ""
    func trace(_ what: String) {
        guard tracing else { return }
        func few(_ levels: [String: Double]) -> String {
            levels.sorted { $0.key < $1.key }
                .map { "\($0.key) \(String(format: "%.3f", $0.value))" }.joined(separator: ", ")
        }
        var parts: [String] = []
        for output in mac.outputs where output.hasVolume {
            let port = ports[output.port]
            parts.append("\(output.port)\(output.listed ? "" : " gone") at \(output.position) idle \(port?.idle ?? -1) play \(port?.play ?? -1) held \(port?.held ?? false)"
                + " 0.9.4 at \(before.level[output.port] ?? -1)")
        }
        if let app {
            let memory = app.localVolumeMemory
            parts.append("memory: remembered [\(few(memory.remembered))] found [\(few(memory.found))] left [\(few(memory.left))] playing \(memory.playing.sorted())")
            parts.append("renderers \(app.engine.renderers.keys.sorted()) running \(app.engine.isRunning) original on \(originalOn.sorted()) default \(mac.defaultUID)")
        }
        parts.append("0.9.4 memory: remembered [\(few(before.memory.remembered))] found [\(few(before.memory.found))] left [\(few(before.memory.left))] playing \(before.memory.playing.sorted())")
        let line = parts.joined(separator: " | ")
        guard line != traced || !what.isEmpty else { return }
        traced = line
        print(String(format: "      T %.3f s ", mac.clock.now - 1000) + what + " " + line)
    }

    /// AudioSync's copy plays with the Mac's own sound on a part of the Multi-Output Device: once after the device was
    /// chosen, for as long as its list takes to be read. False where it is more than that.
    private func bothPlay(_ uid: String, _ gain: Double) -> Bool {
        let louder = 20 * log10(1 + gain)
        if both[uid] == nil {
            guard multiAt >= 0 else { return false }
            both[uid] = (since: mac.clock.now, lasted: nil, dB: 0)
        }
        guard let double = both[uid], double.lasted == nil, louder < 6.03, mac.clock.now - double.since < 0.301 else { return false }
        both[uid]?.dB = max(double.dB, louder)
        count("both sounds on a part of the Multi-Output Device until its list is read, once after it is chosen, 0.3 s and 6 dB at most")
        return true
    }

    private func watch() {
        if silentAt == nil, let engine = app?.engine, engine.isRunning, !engine.originalPlays { silentAt = mac.clock.now }
        guard let watched, step >= watched else { return }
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
            if originalOn.contains(uid), renderer.gain > 1e-6, mac.defaultUID == "multi", bothPlay(uid, renderer.gain) { continue }
            let expected = originalOn.contains(uid) ? 0 : localGain(uid)
            guard abs(renderer.gain - expected) > 1e-6 else { continue }
            if renderer.gain < expected, app.deviceRescanPending {
                count("a gain of 0 until the new default output is listed, 0.3 s at most")
            } else {
                red("A", "a gain that isn't row x zone x Master" + (originalOn.contains(uid) ? " while the Mac plays there" : ""),
                    "\(uid) \(renderer.gain), not \(expected)")
            }
        }
        for (uid, double) in both where double.lasted == nil && !(originalOn.contains(uid) && (engine.renderers[uid]?.gain ?? 0) > 1e-6) {
            both[uid]?.lasted = mac.clock.now - double.since
            longestBoth = max(longestBoth, mac.clock.now - double.since)
            loudestBoth = max(loudestBoth, double.dB)
            trace(String(format: "BOTH on \(uid) for %.3f s, from %.3f s after the choice, %.2f dB louder than the Mac alone",
                         mac.clock.now - double.since, double.since - multiAt, double.dB))
        }
        if let native = app.nativeAirPlay {
            for (id, level) in native.level {
                let key = "ap:native:" + id
                let expected = min(100, (ownOf(key) ?? 0) * zoneOf(key) / 100)
                if abs(level - expected) > 0.01 { red("A", "an AirPlay level that isn't row x zone", "\(id) \(level), not \(expected)") }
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
                } else if abs(castLevel * 100 - expected) > 0.5 { red("A", "a Cast level that isn't row x zone", "\(castLevel * 100), not \(expected)") }
            } else {
                own[key] = zone > 0 ? castLevel * 10_000 / zone : castLevel * 100
            }
            castAskLost = false
            if abs(cast.master - master) > 1e-6 { red("A", "Cast's Master isn't what was set", "\(cast.master), not \(master)") }
        }
        let keys = engine.isRunning && engine.tapSilent
        if (app.volumeKeyTap != nil) != keys {
            red("A", keys ? "the volume keys stay with macOS while AudioSync plays" : "the volume keys are AudioSync's while the Mac plays", "")
        }
        if engine.isRunning {
            if !sessionSeen { (sessionSeen, sessionSpeaker, wasSilent) = (true, app.startHadSpeaker, false) }
            if !engine.originalPlays {
                wasSilent = true
            } else if sessionSpeaker {
                red("C", "the Mac's sound plays in a session started with a speaker on", mac.defaultUID)
            } else if wasSilent {
                red("C", "the Mac's sound came back after a speaker was heard", mac.defaultUID)
            }
        } else {
            sessionSeen = false
        }
        if engine.stops != stopsSeen {
            stopsSeen = engine.stops
            red("C", "the session ended by itself, and the Mac's sound came back", mac.defaultUID)
        }
    }

    /// Where an output stands at another volume than in 0.9.4: at one the user set later, or at the one from before
    /// AudioSync started on it with nothing set since; louder at any other is red.
    private func againstBefore(_ output: Mac.Output) {
        guard let port = ports[output.port], let then = before.level[output.port], abs(then - output.position) > Walk.near else {
            volumeWhy[output.port] = nil
            ports[output.port]?.keyWhileMacPlays = false
            return
        }
        let why = volumeWhy[output.port].map { ": " + $0 } ?? ""
        if abs(output.position - port.last) < Walk.near {
            count("another volume than in 0.9.4, kind 1, the level set last" + why)
        } else if !port.held, abs(output.position - port.idle) < Walk.near, port.setAt < port.startedAt {
            count("another volume than in 0.9.4, kind 2, the level from before Start with nothing set since" + why)
        } else if output.position < then {
            count("another volume than in 0.9.4, quieter")
        } else if !port.held, port.keyWhileMacPlays, let given = port.givenWhileMacPlays,
                  abs(output.position - given) < Walk.near, abs(output.position - port.idle) < Walk.near {
            count("louder than 0.9.4: a volume key pressed while the Mac still plays by itself moves the Mac's own volume")
        } else {
            let chosen = [port.idle, port.play ?? port.idle].contains { abs($0 - output.position) < Walk.near }
            let level = output.position
            guard !reds.contains(where: { $0.port == output.port && abs($0.level - level) < Walk.near }) else { return }
            reds.append(Red(rule: "D", cause: "louder than 0.9.4 at " + (chosen ? "an older level over a newer one" : "a level nobody set") + why
                                + notes(port),
                            detail: String(format: "%.2f s: ", mac.clock.now - 1000) + "\(output.uid) at \(level), \(then) in 0.9.4, \(port.last) set last",
                            step: step, port: output.port, level: level))
        }
    }

    /// After a rest of 3 s or more: the volumes stand where they belong, and nothing is louder than in 0.9.4.
    private func settled() {
        for output in mac.outputs where output.listed && output.hasVolume {
            againstBefore(output)
            guard var port = ports[output.port], !port.owed else { continue }
            if port.held {
                judgeKept(output, &port)
                port.tail = nil
            }
            let expected = port.held ? port.play ?? port.idle : port.idle
            if abs(output.position - expected) > Walk.near {
                let same = abs((before.level[output.port] ?? -1) - output.position) < Walk.near ? ", as in 0.9.4" : ", not in 0.9.4"
                if !port.held, port.unread, same == ", as in 0.9.4", abs(output.position - port.last) < Walk.near {
                    count("an output switched on while it was unplugged stays at the volume set last, the same as in 0.9.4")
                } else if fromPutBack(output, over: overBefore(output, output.position)) {
                    count("such a volume ends " + (same == ", as in 0.9.4" ? "the same as" : "quieter than") + " in 0.9.4")
                } else {
                    red("A", (port.held ? "an output stays off the volume it plays at" : "an output's own volume isn't put back") + notes(port) + same,
                        "\(output.uid) at \(output.position), not \(expected)")
                }
                if port.held {
                    port.play = output.position
                } else {
                    (port.idle, port.leftAt) = (output.position, output.position)
                    port.notes.subtract([Walk.afterAway, Walk.afterQuit])
                }
            }
            // Playing again, its own volume from before the switch-off is still to come.
            port.notes.formIntersection(port.held ? [Walk.jackHeld, Walk.afterAway, Walk.afterQuit, Walk.inFade, Walk.onReturn]
                : [Walk.jackHeld, Walk.afterAway, Walk.afterQuit])
            ports[output.port] = port
        }
        guard let app, app.engine.leaving.isEmpty, !app.engine.isStarting else { return }
        for output in mac.outputs where output.listed && !output.muted {
            let device = mac.loudness(output.uid), then = loudnessBefore(output.uid)
            let original = originalOn.contains(output.uid) ? device : 0
            let ours = app.engine.renderers[output.uid].map { device * $0.gain } ?? 0
            // The volume itself is judged by `againstBefore`.
            let volumeThen = output.hasVolume ? Mac.loudness(at: before.level[output.port] ?? 0) : 1
            let moved = output.hasVolume && volumeThen > 0 ? max(1, Mac.loudness(at: output.position) / volumeThen) : 1
            guard volumeThen > 0, max(original, ours) > then * moved * 1.01 + 1e-9 else { continue }
            let key = "lc:" + output.uid
            let over = "\(output.uid) \(dB(max(original, ours) / then)) 0.9.4"
            if original > ours, app.engine.isRunning {
                count("louder than 0.9.4: the Mac plays on until a speaker is heard")
            } else if let was = before.own[key], was < (ownOf(key) ?? 0) {
                count("louder than 0.9.4: a zone edit keeps what is heard")
            } else if before.master < master, let masterWhy {
                count("louder than 0.9.4: " + masterWhy)
            } else {
                red("D", "louder than 0.9.4, not explained", over)
            }
        }
        for (id, level) in app.nativeAirPlay?.level ?? [:] {
            let key = "ap:native:" + id
            let then = min(100, (before.own[key] ?? ownOf(key) ?? 0) * zoneOf(key) / 100)
            guard gain(level) * gain(master) > gain(then) * gain(before.master) * 1.01 + 1e-9 else { continue }
            if level > then + 0.01 {
                count("louder than 0.9.4: a zone edit keeps what is heard")
            } else if let masterWhy {
                count("louder than 0.9.4: " + masterWhy)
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
                before.level["\(kind.uid)/\(source)"] = level
            }
        }
        for index in mac.outputs.indices {
            if mac.outputs[index].uid == "multi" { mac.outputs[index].parts = ["built-in", "usb"] }
            if mac.outputs[index].uid == "headphones" { mac.outputs[index].listed = false }
        }
        castLevel = Double(dice.below(101)) / 100
        firstSettings(&dice)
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
            gainsBefore = mac.outputs.reduce(into: [:]) { $0[$1.uid] = localGain($1.uid) }
            stepAt.append(mac.clock.now)
            acting = true
            trace("STEP \(next)")
            act(next)
            if let app { stopsSeen = app.engine.stops }
            acting = false
            mac.clock.pass(0) { check() }
            check()
            stand()
            mac.clock.pass(next.gap) { check() }
            stand()
            if next.gap >= 3 { settled() }
            if given["ORDERS_RETURNS"] != nil {
                let shown = uid(shownOutput), port = shown + "/0"
                print(String(format: "      %8.2f s  now %.2f  0.9.4 model %.2f  user's own %.2f  ", mac.clock.now - 1000,
                             mac.output(shown)?.position ?? -1, before.level[port] ?? -1, ports[port]?.idle ?? -1)
                    + "\(mac.output(shown)?.listed == true ? "listed" : "away  ")  after \(next.act.rawValue)")
            }
        }
        mac.wrote = { _, _ in }
        mac.clock.clear()
        app = nil
        return reds
    }

    /// The settings the order starts from: a 0.9.4 file, in one of three orders one a 0.9.5 build has opened since.
    private func firstSettings(_ dice: inout Dice) {
        values = [AppSettings.Keys.presetsMigrated: true, AppSettings.Keys.zonesMigrated: true, AppSettings.Keys.localDelaysMigrated: true]
        let store = makeStore()
        for speaker in ["built-in", "headphones", "usb", "bluetooth", "hdmi", "kitchen", "hall"] where dice.below(3) > 0 { own[key(speaker)] = dice.position() }
        var local: [String: Double] = [:], network: [String: Double] = [:]
        for uid in ["built-in", "headphones", "usb", "bluetooth", "hdmi"] { local[uid] = own["lc:" + uid] }
        for id in Walk.airPlay { network["native:" + id] = own["ap:native:" + id] }
        store.save(levels: local, forKey: AppSettings.Keys.localVolumes)
        store.save(levels: network, forKey: AppSettings.Keys.airplayVolumes)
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
        store.save(zones: zones.map { SpeakerZone(id: $0.id, name: $0.id, members: $0.members, volume: $0.volume) })
        store.save(presets: presets.map { preset in
            SpeakerPreset(id: preset.id, name: preset.id,
                          members: preset.members.map { SpeakerPreset.Member(key: $0.key, volume: $0.own) },
                          zones: preset.zones.sorted { $0.key < $1.key }.map { SpeakerPreset.ZoneVolume(id: $0.key, volume: $0.value) },
                          master: preset.master, gains: Equalizer.Settings().gains)
        })
        store.save(master: master)
        if dice.below(3) == 0 { openedBy095(store, &dice) }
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
        let saved = unmute.to
        let new = AppDelegate(makeStore())
        app = new
        stopsSeen = 0
        sessionSeen = false
        published = 100
        unmute = Unmute(heard: 50, mutedFrom: saved)
        // From a 0.9.5 file it is worked out of a gain, a hair off.
        if abs(new.appModel.masterUnmute.unmuteTo - saved) < 1e-6 { unmute.mutedFrom = new.appModel.masterUnmute.unmuteTo }
        if master != published {
            published = master
            unmute.moved(master)
        }
        own["cc:" + Walk.cast] = nil
        before.own["cc:" + Walk.cast] = nil
        usbBefore = nil
        for port in killedOn { ports[port]?.notes.insert("AudioSync killed while it played") }
        killedOn = []
        let unmuteBefore = before.unmute.to
        before.relaunched()
        if before.unmute.to != unmuteBefore { masterWhy = "it forgot the unmute level at a relaunch" }
        new.launch()
        for output in mac.outputs where output.listed { ports[output.port]?.owed = false }
    }

    private func leave(killed: Bool) {
        guard let old = app else { return }
        if killed {
            for output in mac.outputs where output.hasVolume {
                guard var port = ports[output.port], port.held || (fadesUntil[output.port] ?? 0) > mac.clock.now
                    || abs(output.position - port.idle) > Walk.near else { continue }
                if port.held { port.leftAt = port.idle }
                port.held = false
                (port.owed, port.owedByQuit) = (true, false)
                killedOn.insert(output.port)
                ports[output.port] = port
            }
        } else {
            old.quit()
            follow()
            before.putBack(old, before.memory.playing)
            for output in mac.outputs where output.hasVolume && !output.listed {
                if let port = ports[output.port], abs(output.position - port.idle) > Walk.near {
                    ports[output.port]?.owed = true
                    ports[output.port]?.owedByQuit = true
                }
            }
        }
        before.ended()
        mac.clock.clear()
        mac.listeners = [:]
        app = nil
        wasRunning = false
        fadesUntil = [:]
    }

    private func act(_ step: Step) {
        let speaker = Walk.speakers[step.pick % Walk.speakers.count]
        let position = step.value < 0.08 ? 0 : (step.value * 100).rounded()
        switch step.act {
        case .start: app?.startEngine(origin: .user)
        case .stop:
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
        case .macMute:
            guard let index = mac.index(of: macOutput(step.pick)), mac.outputs[index].listed, mac.outputs[index].hasVolume else { return }
            mac.outputs[index].muted.toggle()
            mac.told(mac.outputs[index].id)
        case .on, .off: switchSpeaker(speaker, step.act == .on)
        case .unplug: unplug(step.pick % 3 == 0 ? "bluetooth" : step.pick % 3 == 1 ? "hdmi" : usb)
        case .plug:
            guard let uid = ["bluetooth", "hdmi", usb].first(where: { mac.output($0)?.listed == false }), let index = mac.index(of: uid) else { return }
            mac.outputs[index].listed = true
            mac.outputs[index].id += 100
            app?.devicesChanged()
            if step.value < 0.4 { setDefault(uid) }
        case .plugElsewhere: plugElsewhere(step)
        case .defaultOutput:
            let listed = mac.outputs.filter(\.listed)
            // A value over 1: AudioSync is told that much later.
            setDefault(listed[step.pick % listed.count].uid, toldAfter: max(0, step.value - 1))
        case .jack where !oneJack:
            guard let index = mac.index(of: "headphones") else { return }
            if mac.outputs[index].listed { return unplug("headphones") }
            mac.outputs[index].listed = true
            mac.outputs[index].id += 100
            app?.devicesChanged()
            if step.value < 0.85 { setDefault("headphones") }
        case .jack:
            guard let index = mac.index(of: "built-in") else { return }
            let output = mac.outputs[index]
            if ports[output.port]?.held == true || ports[output.port]?.owed == true || (fadesUntil[output.port] ?? 0) > mac.clock.now {
                for source in 0...1 { ports["\(output.uid)/\(source)"]?.notes.insert(Walk.jackHeld) }
            }
            mac.outputs[index].source = 1 - mac.outputs[index].source
            mac.told(mac.outputs[index].id)
            app?.defaultOutputChanged()
            app?.pushModel()
        case .networkAway:
            let id = Walk.airPlay[step.pick % 2]
            guard away.insert(id).inserted else { return }
            app?.speakerState(id, step.value < 0.5 ? .unannounced : .retrying)
        case .networkBack:
            guard let id = away.sorted().first else { return }
            away.remove(id)
            app?.nativeAirPlay?.arrive(id, after: mac.dice.between(0.1, 1))
        case .savePreset: savePreset("new\(presets.count)-\(step.pick)")
        case .preset: choosePreset(step.pick)
        }
    }

    private func macOutput(_ pick: Int) -> String { ["built-in", usb, "bluetooth", mac.defaultUID][pick % 4] }

    private func setDefault(_ uid: String, toldAfter late: Double = 0) {
        guard mac.defaultUID != uid else { return }
        mac.defaultUID = uid
        multiAt = uid == "multi" ? mac.clock.now : -1
        both = [:]
        mac.clock.after(late) { app?.defaultOutputChanged() }
    }

    private func unplug(_ uid: String) {
        guard let index = mac.index(of: uid), mac.outputs[index].listed else { return }
        let port = mac.outputs[index].port
        if ports[port]?.held == true {
            ports[port]?.away = true
            ports[port]?.notes.insert(Walk.unplugged)
        }
        if (fadesUntil[port] ?? 0) > mac.clock.now { ports[port]?.notes.insert("unplugged before its own volume was back") }
        mac.outputs[index].listed = false
        mac.listeners[mac.outputs[index].id] = nil
        if mac.defaultUID == uid { setDefault("built-in") }
        app?.engine.lost(uid)
        app?.devicesChanged()
    }

    /// The USB speaker under a new UID, with the volume it was left at or, for an even pick, one the port has of its own.
    private func plugElsewhere(_ step: Step) {
        let ownLevel = step.pick % 2 == 0
        unplug(usb)
        guard let was = mac.output(usb) else { return }
        if app?.localDevices[usb] != nil { usbBefore = usb }
        usbCount += 1
        usb = "usb\(usbCount)"
        var new = Mac.Output(id: was.id + 100, uid: usb, name: was.name, transport: was.transport,
                             level: ownLevel ? [0: Double(Int(step.value * 101)) / 100] : was.level)
        new.muted = was.muted
        mac.outputs.append(new)
        var port = Port(idle: new.position)
        if !ownLevel, let old = ports[was.port] { (port.last, port.setAt, port.startedAt) = (old.last, old.setAt, old.startedAt) }
        ports[new.port] = port
        before.level[new.port] = new.position
        app?.devicesChanged()
    }

    private func press(_ key: VolumeKeys.Key) {
        let running = app?.engine.isRunning == true
        if running {
            if key == .mute { before.unmute.muting(before.master) } else { before.unmute.moved(before.master) }
            before.setMaster(Walk.after(key, before.master, before.unmute.to))
        }
        if let tap = app?.volumeKeyTap {
            if key == .mute { unmute.muting(published) } else { unmute.moved(published) }
            setMaster(Walk.after(key, master, unmute.to))
            tap.deliver(key)
            return
        }
        if running { masterWhy = "a volume key while the Mac plays on moves the Mac's volume, not Master" }
        guard let output = mac.listedDefault, output.hasVolume, let index = mac.index(of: output.uid) else { return }
        let then = running ? nil : before.level[output.port]
        switch key {
        case .up: userSet(output.uid, min(1, output.position + 0.0625), then: then.map { min(1, $0 + 0.0625) })
        case .down: userSet(output.uid, max(0, output.position - 0.0625), then: then.map { max(0, $0 - 0.0625) })
        case .mute:
            mac.outputs[index].muted.toggle()
            mac.told(output.id)
        }
        if running {
            volumeWhy[output.port] = masterWhy
            ports[output.port]?.keyWhileMacPlays = true
        }
    }

    private func moveRow(_ speaker: String, _ position: Double) {
        let key = self.key(speaker), zone = zoneOf(key)
        if key.hasPrefix("lc:") {
            own[key] = position
            before.own[key] = nil
            app?.setLocalVolume(uid(speaker), position)
            return
        }
        if zone > 0 {
            own[key] = position * 100 / zone
            before.own[key] = nil
        }
        if speaker == Walk.cast { app?.setCastVolume("cast:" + speaker, position) } else { app?.setNativeAirPlayVolume("native:" + speaker, position) }
    }

    private func switchSpeaker(_ speaker: String, _ on: Bool) {
        guard let app else { return }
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
        let members = on.map { KeptPreset.Member(key: $0, own: ownOf($0), before: before.own[$0] ?? ownOf($0)) }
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
            for z in zones.indices { zones[z].volume = preset.zones[zones[z].id] ?? zones[z].volume }
            for member in preset.members where listed.contains(member.key) {
                guard let volume = member.own else { continue }
                own[member.key] = volume
                before.own[member.key] = member.before == volume ? nil : member.before
            }
        }
        app.recallPreset(preset.id, from: .app)
    }
}

// MARK: Running

SystemMaster.isOn = false
/// The speakers and the headphone jack as one output with two volumes, as on Macs before 2018; its orders are counted apart.
let oneJack = Foundation.ProcessInfo.processInfo.environment["ORDERS_JACK"] == "one"
var tracing = false, shownOutput = "built-in"
var walk = Walk(Order(seed: 0))
var longestBoth = 0.0, loudestBoth = 0.0

func play(_ order: Order) -> [Red] {
    let played = Walk(order)
    walk = played
    var reds = played.run()
    reds.removeAll { red in
        guard let port = red.port, let stayed = levelIn094(order, red.step, port), abs(stayed - red.level) < Walk.near else { return false }
        played.count("another volume than in 0.9.4, the same end as in 0.9.4 without the unplug")
        return true
    }
    walk = played
    return reds
}

/// Where 0.9.4 leaves `port` after `step` when nothing is ever unplugged; nil for an order without an unplug, and for a new port.
func levelIn094(_ order: Order, _ step: Int, _ port: String) -> Double? {
    guard port == "usb/0" || !port.hasPrefix("usb") else { return nil }
    var stayed = order
    var plugged = false
    stayed.steps = order.steps.prefix(step + 1).filter { step in
        if step.act == .jack, port == "headphones/0", !oneJack {
            defer { plugged = true }
            return !plugged
        }
        return ![.unplug, .plug, .plugElsewhere].contains(step.act)
    }
    guard stayed.steps.count <= step else { return nil }
    walk = Walk(stayed)
    _ = walk.run()
    return walk.before.level[port]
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

/// A volume key pressed from 0.1 s before the first speaker is heard to 0.5 s after: it moves the Mac's volume or Master, and
/// nothing plays more than one key step louder than without it. Returns what is red.
func keyWhileASpeakerComesUp() -> [String] {
    typealias Scene = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var reds: [String] = []
    func played(_ scene: Scene, _ seed: UInt64) -> Walk {
        var order = Order(seed: seed), dice = Dice(seed)
        order.steps = scene.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        let new = Walk(order)
        new.watched = scene.count - 1
        walk = new
        for red in new.run() { reds.append("\(red.title), \(red.detail)") }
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
                comesUp = (alone.silentAt ?? 0) - (alone.stepAt.last ?? 0)
                if comesUp >= 0.12 { break }
                seed += 1
            }
            for key in [Step.Act.keyUp, .keyDown] {
                let press: Scene = [(key, 0, 0, 4)]
                var moved: [String] = []
                for number in -5...25 {
                    let on: Scene = [(.on, speaker, 0, comesUp + Double(number) * 0.02)]
                    let without = played(first + on + nothing, seed), with = played(first + on + press, seed)
                    let at = String(format: "%+.2f s", (with.stepAt.last ?? 0) - (with.silentAt ?? 0))
                    guard comesUp >= 0.12, with.stood.count == 2, without.stood.count == 2 else {
                        reds.append("the test itself: the scene didn't play")
                        continue
                    }
                    let volume = zip(with.stood, without.stood).contains { abs($0.volume - $1.volume) > Walk.near }
                    let master = zip(with.stood, without.stood).contains { abs($0.master - $1.master) > 1e-6 }
                    moved.append(at + (volume && master ? " both" : volume ? " Mac" : master ? " Master" : " NOTHING"))
                    let what = "\(key.rawValue) \(at) from the first sound of \(name)" + (streaming ? ", AudioSync already on" : "")
                    if volume, master { reds.append(what + " moves the Mac's volume and Master") }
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

let given = Foundation.ProcessInfo.processInfo.environment
let orders = given["ORDERS"].flatMap { Int($0) } ?? 200
let firstSeed = given["ORDERS_SEED"].flatMap { UInt64($0) } ?? 1
var perRule: [String: Int] = [:], causes: [String: (count: Int, order: Order)] = [:], allowed: [String: Int] = [:]
if given["ORDERS_RETURNS"] != nil {
    typealias Written = [(act: Step.Act, pick: Int, value: Double, gap: Double)]
    var returns: [(name: String, steps: Written)] = []
    for delay in [0.02, 0.1, 0.2, 0.3, 0.4, 0.5, 0.55, 0.62, 0.7] {
        returns.append((name: "down \(delay) s after Stop, the volume set while the Mac still played", steps:
            [(.macVolume, 0, 0.3, 1), (.start, 0, 0, 1), (.on, 0, 0, 0), (.macVolume, 0, 0.6, 3.5), (.stop, 0, 0, delay), (.keyDown, 0, 0, 4)]))
        returns.append((name: "down \(delay) s after Stop, the volume set while AudioSync played", steps:
            [(.macVolume, 0, 0.3, 1), (.on, 0, 0, 3.5), (.macVolume, 0, 0.6, 1), (.stop, 0, 0, delay), (.keyDown, 0, 0, 4)]))
    }
    func joined(_ parts: Written...) -> Written { parts.flatMap { $0 } }
    let first: Written = [(.macVolume, 2, 0.895, 1), (.on, 3, 0, 3.5), (.macVolume, 2, 0.5, 1.5)]
    let after: Written = [(.macVolume, 2, 0.2, 1.5), (.start, 0, 0, 3.5), (.stop, 0, 0, 4)]
    let away: Written = [(.unplug, 0, 0, 2), (.plug, 0, 1, 3.5)], stop: Written = [(.stop, 0, 0, 4)]
    let lower: Written = [(.macVolume, 2, 0.2, 1.5)], blip: Written = [(.unplug, 0, 0, 0.1), (.plug, 0, 1, 3.5)]
    returns.append((name: "BT a: killed, launched away, 0.2 set, Start, Stop",
                    steps: joined(first, [(.kill, 0, 0, 0.5), (.unplug, 0, 0, 1), (.launch, 0, 0, 2), (.plug, 0, 1, 3.5)], after)))
    returns.append((name: "BT b: unplugged while it plays, quit, launched away, 0.2 set, Start, Stop",
                    steps: joined(first, [(.unplug, 0, 0, 2), (.quit, 0, 0, 1), (.launch, 0, 0, 2), (.plug, 0, 1, 3.5)], after)))
    returns.append((name: "BT a untouched: killed, launched away, Start, Stop",
                    steps: joined(first, [(.kill, 0, 0, 0.5), (.unplug, 0, 0, 1), (.launch, 0, 0, 2), (.plug, 0, 1, 3.5), (.start, 0, 0, 3.5)], stop)))
    returns.append((name: "BT b untouched: unplugged while it plays, quit, launched away, Start, Stop",
                    steps: joined(first, [(.unplug, 0, 0, 2), (.quit, 0, 0, 1), (.launch, 0, 0, 2), (.plug, 0, 1, 3.5), (.start, 0, 0, 3.5)], stop)))
    returns.append((name: "BT replug in the session, nobody touches the volume, Stop", steps: joined(first, away, stop)))
    returns.append((name: "BT never unplugged, nobody touches the volume, Stop", steps: joined(first, stop)))
    returns.append((name: "BT never unplugged, 0.2 set, Stop", steps: joined(first, lower, stop)))
    returns.append((name: "BT replug in the session, 0.2 set after it, Stop", steps: joined(first, away, lower, stop)))
    returns.append((name: "BT back after 0.1 s, nobody touches the volume, Stop", steps: joined(first, blip, stop)))
    returns.append((name: "BT back after 0.1 s, 0.2 set after it, Stop", steps: joined(first, blip, lower, stop)))
    for delay in [0.1, 0.377] {
        returns.append((name: "down \(delay) s after Stop, nothing else set", steps:
            [(.macVolume, 0, 0.3, 1), (.on, 0, 0, 3.5), (.stop, 0, 0, delay), (.keyDown, 0, 0, 4)]))
    }
    for (name, pick, value) in [("the old port's volume", 1, 0.0), ("0.05 of its own", 0, 0.05), ("0.8 of its own", 0, 0.8)] {
        returns.append((name: "USB played at 0.1, 0 set after Stop, another port with \(name), Start, Stop", steps:
            [(.macVolume, 1, 0.1, 1), (.on, 2, 0, 3.5), (.stop, 0, 0, 4), (.macVolume, 1, 0, 1), (.plugElsewhere, pick, value, 1),
             (.start, 0, 0, 4), (.stop, 0, 0, 4)]))
        returns.append((name: "USB played at 0.8, 0.05 set after Stop, another port with \(name), Start, Stop", steps:
            [(.macVolume, 1, 0.8, 1), (.on, 2, 0, 3.5), (.stop, 0, 0, 4), (.macVolume, 1, 0.05, 1), (.plugElsewhere, pick, value, 1),
             (.start, 0, 0, 4), (.stop, 0, 0, 4)]))
    }
    for late in [0, 0.05, 0.1, 0.3, 0.5] {
        returns.append((name: "MULTI chosen, told \(late) s later, the USB row on at once, then away and back", steps:
            [(.start, 0, 0, 1), (.row, 2, 1, 0), (.zone, 1, 1, 0), (.master, 0, 1, 1), (.defaultOutput, 4, 1 + late, 0), (.on, 2, 0, 4),
             (.defaultOutput, 3, 0, 1), (.defaultOutput, 4, 1 + late, 4), (.stop, 0, 0, 3)]))
        returns.append((name: "MULTI chosen, told \(late) s later, while the USB speaker plays", steps:
            [(.row, 2, 1, 0), (.zone, 1, 1, 0), (.master, 0, 1, 1), (.on, 2, 0, 4), (.defaultOutput, 4, 1 + late, 4), (.stop, 0, 0, 3)]))
    }
    for late in [0, 0.1] {
        returns.append((name: "USB at 0.1, played at 0.8 before; Start, MULTI chosen, told \(late) s later, the USB row on at once", steps:
            [(.row, 2, 1, 0), (.zone, 1, 1, 0), (.master, 0, 1, 0.5), (.macVolume, 1, 0.1, 0.5), (.on, 2, 0, 3.5), (.macVolume, 1, 0.8, 1),
             (.stop, 0, 0, 4), (.off, 2, 0, 1), (.start, 0, 0, 1), (.defaultOutput, 4, 1 + late, 0.02), (.on, 2, 0, 4), (.stop, 0, 0, 4)]))
    }
    for entry in returns {
        shownOutput = entry.name.hasPrefix("BT") ? "bluetooth" : entry.name.hasPrefix("USB") ? "usb" : "built-in"
        print("  RETURN \(entry.name)")
        var order = Order(seed: 1), dice = Dice(1)
        order.steps = entry.steps.map { Step(act: $0.act, pick: $0.pick, value: $0.value, gap: $0.gap, seed: dice.next()) }
        walk = Walk(order)
        tracing = true
        for red in walk.run() { print("      ✗ \(red.title), \(red.detail)") }
        for name in walk.named.sorted() { print("      allowed: \(name)") }
    }
    exit(0)
}
let written = [Order.unpluggedAfterStop, Order.ownRowWhilePlayingOn, Order.unpluggedAndQuit, Order.keyAfterStop,
               Order.anotherPortAfterStop]
let sceneReds: [String] = []
for red in sceneReds { print("  ✗ in the scene of a key while a speaker comes up, \(red)") }
for number in 0..<orders {
    let seed = firstSeed + UInt64(number)
    let order = number < orders ? Order(seed: seed) : written[(number - orders) % 5](seed)
    let reds = play(order)
    for rule in Set(reds.map(\.rule)) { perRule[rule, default: 0] += 1 }
    for title in Set(reds.map(\.title)) { causes[title, default: (count: 0, order: order)].count += 1 }
    for name in walk.named { allowed[name, default: 0] += 1 }
}
print("  \(orders) orders of 40 steps\(oneJack ? ", the speakers and the jack one output," : "") from seed \(firstSeed) and 100 written ones; red in A \(perRule["A"] ?? 0), B \(perRule["B"] ?? 0), "
    + "C \(perRule["C"] ?? 0), D \(perRule["D"] ?? 0), the test itself \(perRule["test"] ?? 0)")
for (name, count) in allowed.sorted(by: { $0.value > $1.value }) { print("  allowed, in \(count) orders: \(name)") }
for (title, cause) in causes.sorted(by: { $0.value.count > $1.value.count }) {
    print("  ✗ in \(cause.count) orders, \(title)")
    guard let short = shrunk(cause.order, title) else {
        print("      seed \(cause.order.seed): not red when played again")
        continue
    }
    print("      seed \(cause.order.seed), \(short.order.steps.count) steps, \(short.red.detail)")
    for step in short.order.steps { print("      \(step)") }
    tracing = true
    _ = play(short.order)
    tracing = false
}
print(causes.isEmpty && sceneReds.isEmpty ? "ORDERS PASSED" : "\(causes.count) CAUSE(S), \(sceneReds.count) in the scene")
exit(causes.isEmpty && sceneReds.isEmpty ? 0 : 1)
