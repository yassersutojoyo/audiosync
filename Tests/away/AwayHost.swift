// A template, not compiled as it is: Tests/away/cut.py puts the app
// delegate's own functions in place of CUT, once per version. What stands
// here replaces what they reach outside the suite, so it plays nothing.
import AppKit
import AVFoundation
import CoreAudio

final class AwayHost {
    static let away = "native:0A0A0A0A0A0A"
    static let refuser = "AABBCCDDEEFF"

    /// Stands in for the engine: it opens no capture, and keeps what the app
    /// asked the tap to do with the Mac's own sound.
    final class Engine {
        private(set) var isRunning = false
        private(set) var isStarting = false
        /// Whether the tap mutes; nil without a tap.
        private(set) var tapMutes: Bool?
        var silencesSource = true {
            didSet { if isRunning { tapMutes = asks(silencesSource) } }
        }
        let captureRate = 48_000.0
        let activeOutputUIDs: [String] = []
        let startedOutputUIDs: [String] = []
        private let asks: (Bool) -> Bool
        private var started: ((Error?) -> Void)?

        init(asks: @escaping (Bool) -> Bool) { self.asks = asks }

        func start(source: AudioSource, inputPair: Int = 0, rebuild: Bool = false,
                   started: ((Error?) -> Void)? = nil) throws {
            tapMutes = asks(silencesSource)
            isStarting = true
            self.started = started
            if started == nil { captureOpened() }
        }

        func captureOpened() {
            guard isStarting else { return }
            isStarting = false
            isRunning = true
            let report = started
            started = nil
            report?(nil)
        }

        func stop(putBackVolumes: () -> Void = {}) {
            isRunning = false
            isStarting = false
            started = nil
            tapMutes = nil
            putBackVolumes()
        }
    }

    final class Master {
        func start(_ output: SystemMaster.Output?, silenced: Bool) {}
        func stop() {}
        func joins(_ heard: Bool) {}
        func silences(_ on: Bool) {}
        func position(for output: String?) -> Double { 100 }
    }

    let engine = Engine(asks: AwayHost.tapMutes)
    let systemMaster = Master()
    let masterVolume = 100.0
    var nativeAirPlay: NativeAirPlay? = NativeAirPlay(onChange: { _ in }, onEvent: { _, _ in })
    let text = UIStrings()
    var enabledAirPlay: Set<String> = []
    var enabledLocal: Set<String> = []
    let castSwitchedOn: Set<String> = []
    var castModel = CastModel()
    var airplayOrder: [String] = []
    var airplayVolume: [String: Double] = [:]
    var localOrder: [String] = []
    var localVolumeMemory = LocalVolumeMemory()
    var everyTimeGuard = EveryTimeGuard()
    var ownOutput = OwnOutput()
    var stallRetry = OutputStallRetry()
    var runawayRetry = OutputRunawayRetry()
    var refusalRetry = OutputRefusalRetry()
    var goneNotices = OutputGoneNotices()
    let briefLoss = LocalBriefLoss()
    var setupCaptureProbe: SourceCapture?
    var audioSource = AudioSource.system
    var inputPairs: [String: Int] = [:]
    let currentInputPair = 0
    let networkWaitMs: Double? = nil
    let speakerCanBeHeard = false
    let captureInterrupted = false
    var userStarts = 0
    var userStopped = false
    var autoStartFailed = false
    var midRebuild = false
    var startHadSpeaker = false
    var sessionHadSpeaker = false
    var session = 0

    func pushModel() { follow() }
    func refreshStreamingViews() { follow() }
    func applyAirPlaySelection() { syncNativeSpeakers() }
    func permissionAllows(_ permission: Permission, state: PermissionState, origin: StartOrigin) -> Bool { true }
    func beginSwitch(_ change: CaptureSwitch.Change, starts: Bool, origin: StartOrigin) -> Bool { true }
    func storeSwitch(_ change: CaptureSwitch.Change, new: Bool) {}
    func finishSwitch(_ change: CaptureSwitch.Change, _ outcome: CaptureSwitch.Outcome,
                      fromRate: Double, origin: StartOrigin) {}
    func askMicrophone(origin: StartOrigin) {}
    func failStart(_ message: String, origin: StartOrigin, settings: PrivacyPane? = nil, shortName: String? = nil) {}
    func notify(_ message: String, origin: StartOrigin, subject: String, style: NSAlert.Style = .warning,
                settings: PrivacyPane? = nil, shortName: String? = nil) {}
    func clearNotices(_ subjects: [String]) {}
    func sourceAppQuit(_ bundleID: String, _ action: SourceQuit.Action) {}
    func chosenInputName() -> String { "" }
    func nativeCaptureStarted() {}
    func defaultOutput() -> SystemMaster.Output? { nil }
    func syncCast() {}
    func syncLocalOutputs(origin: StartOrigin) {}
    func logSessionLead(session started: Int) {}
    func startInputLevel() {}
    func verifyAudioFlowing(origin: StartOrigin) {}
    func offerVolumeKeysAccess() {}
    func putBackLocalVolumes(_ uids: Set<String>) {}
    func systemVolume(_ uid: String) -> Double? { nil }
    func retimeLocalOutputs() {}
    func closeWithdrawnPrompt() {}
    func giveFirstRows(_ ids: [String], airplay: Bool) {}
    func sendNativeRowLevel(_ id: String) -> Double { 100 }
    func turnOffAppearedAsking(_ asking: [NativeAirPlayPlan.TurnOff]) {}
    func autoConnect(_ keys: [String]) {}
    func updatePtpPortNotice(_ change: (inout PtpPortNotice) -> Void) {}
    func nativeLabel(_ receiver: String) -> String { receiver }
    func nativeTurnOffText(_ id: String, _ reason: NativeTurnOff, onThisMac: Bool) -> String? { nil }
    func shownName(airPlay id: String) -> String { id }
    static func inputEventNote() -> String { "a test" }

    func adoptNativeRows(_ model: NativeAirPlayModel, stopped: Bool) -> NativeRowsAdoption {
        let adoption = model.adopt(enabled: enabledAirPlay, known: airplayOrder, stopped: stopped,
                                   everyTime: &everyTimeGuard)
        airplayOrder = adoption.rows
        return adoption
    }

    /// A second speaker appears and is switched on, and the sender reports
    /// that it wants a password; then the menu's Stop. `away`: a speaker of
    /// an earlier run is still switched on and never appears.
    func refusal(away: Bool) -> [String] {
        guard let native = nativeAirPlay else { return [] }
        if away { enabledAirPlay.insert(Self.away) }
        native.model.apply(.appeared(NativeReceiver(id: Self.refuser, name: "Refuser", model: "",
                                                    availability: .available, reason: nil, hints: [])))
        enabledAirPlay.insert(NativeAirPlayID.app(Self.refuser))
        startEngine(origin: .automatic)
        engine.captureOpened()
        var seen = [state("started")]
        let outcome = native.model.apply(NativeSpeakerEvent.error(id: Self.refuser, .passwordRequired,
                                                                  retryMs: nil, detail: ""))
        if case .turnOff(let id, let reason)? = outcome {
            turnOffNativeSpeaker(id, reason: reason, origin: .automatic)
        }
        seen.append(state("refused"))
        setStreaming(false, fromMenu: true)
        seen.append(state("Stop"))
        return seen
    }

    private func state(_ moment: String) -> String {
        let tap = engine.tapMutes.map { $0 ? "a tap that mutes" : "a tap that doesn't mute" } ?? "no tap"
        return "\(moment): session \(streamingShown ? "on" : "off"), \(tap), \(enabledAirPlay.count) on"
    }

    // CUT
}
