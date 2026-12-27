// The scenes of Tests/ordertest.swift played once more inside v0.9.4: Tests/orders-in-094.sh builds this file with the tag's own sources and the
// AppDelegate functions it copies out of them. The clock, the Mac, its devices and the engine are the same text ordertest.swift plays on.
import AppKit
import CAudioSyncCore
import CoreAudio
import Foundation

/// How long each start and each fade took in the scene, in turn.
final class Walk {
    var opens: [Double] = [], lasts: [Double] = []
    private(set) var ranOut = false
    private func next(_ times: inout [Double], _ drawn: Double) -> Double {
        guard !times.isEmpty else {
            ranOut = true
            return drawn
        }
        return times.removeFirst()
    }
    func startBegins(drawn: Double) -> (number: Int, seconds: Double) { (number: 0, seconds: next(&opens, drawn)) }
    func startOpened(_ number: Int, after seconds: Double) {}
    func stopBegins() -> Double { mac.clock.now }
    func fades(drawn: Double) -> Double { next(&lasts, drawn) }
    func draws(_ what: String, _ low: Double, _ high: Double) -> Double { mac.dice.between(low, high) }
    func fadeEnds(_ stopped: Double) {}
    func ownSoundReturns() {}
}
var walk = Walk()

final class AppDelegate: NSObject {
    typealias Keys = AppSettings.Keys
    struct Calibration {
        var soloUID: String?
        var localSolo: String?
    }

    let engine = OrderEngine()
    let devices = MacDevices()
    let store: SettingsStore
    let text = UIStrings()
    let freshInstall = false
    private(set) lazy var deviceVolumes = makeDeviceVolumes()
    var localVolumeMemory: LocalVolumeMemory
    var enabledAirPlay: Set<String>
    var enabledLocal: Set<String> {
        didSet {
            guard enabledLocal != oldValue else { return }
            store.save(ids: enabledLocal, forKey: Keys.enabledLocal)
            briefLoss.followSwitches(from: oldValue, to: enabledLocal)
        }
    }
    var masterVolume: Double
    var localVolume: [String: Double] {
        didSet { if localVolume != oldValue { store.save(levels: localVolume, forKey: Keys.localVolumes) } }
    }
    var localOffsetMs: [String: Double] = [:]
    var airplayVolume: [String: Double]
    var groups: [SpeakerGroup] = []
    var zones: [SpeakerZone] {
        didSet { if zones != oldValue { store.save(zones: zones) } }
    }
    var presets: [SpeakerPreset] {
        didSet { if presets != oldValue { store.save(presets: presets) } }
    }
    var autoConnect: Set<String> = []
    var speakerNames: SpeakerNames
    var hiddenSpeakers: HiddenSpeakers
    let showVirtualDevices = false
    var midRebuild = false
    var startHadSpeaker = false
    var sessionHadSpeaker = false
    var captureInterrupted = false
    var session = 0
    var deviceRescanPending = false
    var localOrder: [String] = []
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
    var goneNotices = OutputGoneNotices()
    var calibrationRun: Calibration?
    var calibrateAllRun: Calibration?

    /// As v0.9.4's AppDelegate.swift, 378 to 422, for what the functions here read.
    init(_ store: SettingsStore) {
        self.store = store
        let saved = store.load()
        enabledAirPlay = saved.enabledAirPlay
        enabledLocal = saved.enabledLocal
        masterVolume = saved.master
        localVolume = saved.localVolumes
        airplayVolume = saved.airplayVolumes
        zones = saved.zones
        presets = saved.presets
        speakerNames = saved.speakerNames
        hiddenSpeakers = saved.hiddenSpeakers
        localVolumeMemory = LocalVolumeMemory(remembered: saved.systemVolumesRemembered, found: saved.systemVolumesFound,
                                              left: saved.systemVolumesLeft)
        super.init()
    }

    /// As its launch, 481 and 482, and the engine's callback for a lost output.
    func launch() {
        engine.onOutputGone = { [weak self] uid, loss in
            guard let self else { return }
            self.goneNotices.lost(uid, loss)
            self.noteRelinked(uid)
            self.devicesChanged()
        }
        recoverLocalVolumes()
        reconcileLocal()
    }
    /// As its +Engine's startEngine and startFinished, for a source that needs no permission.
    func startEngine(origin: StartOrigin) {
        guard !engine.isStarting, !engine.isRunning else { return }
        let hasSpeaker = StreamingPolicy.hasSpeaker(enabledAirPlay: playableAirPlay.union(castSwitchedOn), enabledLocal: enabledLocal)
        guard StreamingPolicy.starts(hasSpeaker: hasSpeaker, continuing: false, hadSpeaker: sessionHadSpeaker, origin: origin) else {
            return refreshStreamingViews()
        }
        briefLoss.restart()
        stallRetry.reset()
        runawayRetry.reset()
        refusalRetry.reset()
        startHadSpeaker = hasSpeaker
        engine.start { [weak self] in
            guard let self, lie != "start by hand" else { return }
            self.midRebuild = false
            self.sessionHadSpeaker = hasSpeaker
            self.session += 1
            self.syncLocalOutputs(origin: origin)
            self.refreshStreamingViews()
        }
        refreshStreamingViews()
    }
    /// What its pushModel does about the outputs' volumes.
    func pushModel() {
        if lie == "model push" { return }
        noteSessionSpeaker()
        _ = followDeviceVolumes()
    }
    /// As its performQuitSteps, 843 to 848.
    func quit() {
        stopEngine(.quitting)
        engine.finishStopping()
        putBackLocalVolumes(localVolumeMemory.playing)
        deviceVolumes.stopFollowing()
    }
    /// As its +DeviceVolume's, on this test's outputs and clock.
    func makeDeviceVolumes() -> DeviceVolumes {
        let volumes = DeviceVolumes(access: HeardVolumes(), schedule: { mac.clock.after(0, $0) }, log: { _ in })
        volumes.onLevel = { [weak self] uid, level in
            guard let self, lie != "levels" else { return }
            let before = self.localVolumeMemory
            self.localVolumeMemory.reported(uid, level: level)
            if self.localVolumeMemory != before { self.saveLocalVolumes() }
        }
        return volumes
    }
    func setNetwork(_ id: String, _ on: Bool) {
        if lie == "network rows" { return }
        if on { enabledAirPlay.insert(id) } else { enabledAirPlay.remove(id) }
        if on, !engine.isRunning { startEngine(origin: .user) } else { stopIfIdle() }
        pushModel()
    }

    var playableAirPlay: Set<String> { enabledAirPlay }
    var castSwitchedOn: Set<String> { [] }
    var streamingShown: Bool { CaptureOpen.switchOn(running: engine.isRunning, starting: engine.isStarting) }
    func calibratePlayingIDs() -> Set<String> { Set(engine.activeOutputUIDs).union(engine.isRunning ? enabledAirPlay : []) }
    func noteLocalDeviceList(_ devices: [AudioDevices.Device]) {
        localListed = devices.map(\.uid)
        freshLinks.noteListing(localListed, now: mac.clock.now, session: engine.isRunning ? session : nil)
        localReference = "built-in"
        briefLoss.noteListing(localListed, enabled: enabledLocal, reference: localReference, now: mac.clock.now)
    }
    func noteRelinked(_ uid: String) { freshLinks.relinked(uid: uid, now: mac.clock.now) }
    func scheduleStallRetry(atS: Double) {
        mac.clock.after(max(atS - mac.clock.now, 0) + 0.1) { [weak self] in self?.syncLocalOutputs(origin: .automatic) }
    }
    func outputRefused(_ uid: String, _ refusal: String, busy: Bool, nowS: Double) {
        scheduleStallRetry(atS: refusalRetry.refused(uid, nowS: nowS, busy: busy).retryAtS)
    }
    func noteFreshLinkStart(_ uid: String, _ device: AudioDevices.Device) {}
    func localHoldBackTargets() -> [String: Double] { [:] }
    func retimeLocalOutputs() {}
    func checkBriefLosses() {}
    func migrateLocalDelays(listed: [AudioDevices.Device]) {}
    func seedBluetoothOffsets(listed: [AudioDevices.Device]) {}
    func autoConnect(_ keys: [String]) {}
    func syncNativeSpeakers() {}
    func syncCast() {}
    func endNativePinSessions(_ cause: StreamEnd, streaming: Bool, midRebuild: Bool) {}
    func pushSources() {}
    func clearNotices(_ subjects: some Sequence<String>) {}
    func postNotice(_ message: String, subject: String, shortName: String? = nil) {}
    func showAlert(_ message: String, style: NSAlert.Style) {}
    func shownName(local uid: String, system: String) -> String { system }
}

/// One scene: its acts at their times, and after each step where the outputs stand here, by the functions cut out of the tag, and in AudioSync.
final class Scene {
    let name: String
    var lines: [[String]] = []
    var differs: String?
    private(set) var looks: [String: [String]] = [:]
    private var values: [String: Any] = [:]
    private var app: AppDelegate?

    init(_ name: String) { self.name = name }

    func play() {
        mac = Mac()
        walk = Walk()
        walk.opens = lines.filter { $0[0] == "opens" }.compactMap { Double($0[2]) }
        walk.lasts = lines.filter { $0[0] == "fades" }.compactMap { Double($0[2]) }
        for line in lines {
            guard let at = Double(line[1]) else { continue }
            if at > mac.clock.now + 1e-6 { mac.clock.pass(at - mac.clock.now + 1e-9) {} }
            act(line[0], Array(line[2...]))
        }
        if walk.ranOut || !walk.opens.isEmpty || !walk.lasts.isEmpty { differs = differs ?? "starts or stops at other moments" }
        mac.clock.clear()
        app = nil
    }

    private func act(_ act: String, _ to: [String]) {
        let uid = to.first ?? "", index = mac.index(of: uid)
        switch act {
        case "listed": list(to)
        case "away": index.map { mac.outputs[$0].listed = false }
        case "settings":
            let stored = Data(base64Encoded: uid).flatMap { try? PropertyListSerialization.propertyList(from: $0, format: nil) }
            values = stored as? [String: Any] ?? [:]
        case "launch":
            let new = AppDelegate(SettingsStore(read: { [unowned self] in self.values[$0] }, write: { [unowned self] in
                if lie != "store" { self.values[$1] = $0 }
            }))
            app = new
            new.launch()
        case "quit", "kill":
            if act == "quit" { app?.quit() }
            mac.clock.clear()
            mac.listeners = [:]
            app = nil
        case "start": app?.startEngine(origin: .user)
        case "stop":
            app?.stopEngine(.powerSwitch)
            app?.pushModel()
        case "row": app?.setLocalEnabled(uid, to[1] == "true")
        case "network": app?.setNetwork(uid, to[1] == "true")
        case "level": app?.setLocalVolume(uid, Double(to[1]) ?? 0)
        case "slide": app?.setSystemVolume(uid, Double(to[1]) ?? 0)
        case "set":
            guard let index, let level = Double(to[1]) else { return }
            let was = mac.outputs[index]
            mac.outputs[index].level[was.source] = level
            if level > 0 { mac.outputs[index].muted = false }
            if was.position != level || was.muted && level > 0 { mac.told(was.id) }
        case "mute":
            guard let index else { return }
            mac.outputs[index].muted.toggle()
            mac.told(mac.outputs[index].id)
        case "default": mac.defaultUID = uid
        case "answers":
            guard let index else { return }
            mac.outputs[index].refuses = false
            mac.outputs[index].readable = true
        case "readable": index.map { mac.outputs[$0].readable = to[1] == "true" }
        case "refuses": index.map { mac.outputs[$0].refuses = true }
        case "gone":
            guard let index else { return }
            mac.outputs[index].listed = false
            mac.listeners[mac.outputs[index].id] = nil
            app?.engine.lost(uid)
            app?.devicesChanged()
        case "wake": app?.reconcileLocal(keepListed: true)
        case "restart": app?.restart(after: Double(uid) ?? 0, refused: Int(to[1]) ?? 0)
        case "pushes": app?.pushModel()
        case "acted": mac.clock.pass(1e-9) {}
        case "look": look(to)
        default: break
        }
    }
    private func list(_ to: [String]) {
        guard to.count == 10, let id = UInt32(to[1]), let transport = UInt32(to[3]), let source = UInt32(to[5]), let level = Double(to[6]) else { return }
        var output = Mac.Output(id: id, uid: to[0], name: to[2], transport: transport, hasVolume: to[4] == "true", level: [source: level])
        (output.source, output.muted, output.readable, output.refuses) = (source, to[7] == "true", to[8] == "true", to[9] == "true")
        if let index = mac.index(of: to[0]) { mac.outputs[index] = output } else { mac.outputs.append(output) }
        app?.devicesChanged()
    }
    private func look(_ to: [String]) {
        guard let output = mac.outputs.first(where: { $0.port == to[0] }), let cut = Double(to[1]), let ours = Double(to[2]) else { return }
        looks[to[0], default: []].append(String(format: "%.2f|%.2f|%.2f", output.position, cut, ours))
        if abs(output.position - cut) > 0.0015, differs == nil {
            differs = String(format: "\(to[0]) at %.4f in v0.9.4, %.4f by its cut functions, %.2f s", output.position, cut, mac.clock.now - 1000)
        }
    }
}

var scenes: [Scene] = []
for line in (try? String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8))?.split(separator: "\n") ?? [] {
    let fields = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
    if fields[0] == "scene" { scenes.append(Scene(fields[1])) } else if fields.count > 1 { scenes.last?.lines.append(fields) }
}
let quiet = lie != ""
if !quiet { print("  after each step: v0.9.4 itself|its volume functions cut out|AudioSync") }
let byHand = ["start by hand", "model push", "network rows"].contains(lie)
var apart = 0, held = 0, unnamed = 0
for scene in scenes {
    scene.play()
    held += scene.looks.values.reduce(0) { $0 + $1.count }
    if let differs = scene.differs {
        if !scene.name.hasPrefix("only printed") { apart += 1 }
        if byHand {
            if scene.name.hasPrefix("seed ") { unnamed += 1 } else { print("    decides \(scene.name)") }
        } else if !quiet || apart == 1, !scene.name.hasPrefix("only printed") || !quiet {
            print("  ✗ \(scene.name): \(differs)")
        }
    }
    guard !quiet, !scene.name.hasPrefix("seed ") || scene.differs != nil else { continue }
    for (port, looks) in scene.looks.sorted(by: { $0.key < $1.key }) where Set(looks).count > 1 { print("    \(scene.name), \(port): " + looks.joined(separator: ", ")) }
}
print("  \(scenes.count) scenes, \(held) looks, apart in \(apart)" + (quiet ? " with the stand-in for \(lie) lying" : "") + (byHand ? ", \(unnamed) of them without a name" : ""))
exit(scenes.isEmpty || apart > 0 ? 1 : 0)
