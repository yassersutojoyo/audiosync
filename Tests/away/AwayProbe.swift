import AppKit
import CoreAudio

/// Watches the app itself, launched with speakers saved as on, and prints what
/// its session, its capture tap and its switches do. Tests/away/run.sh copies
/// this beside the app's sources and starts it from main.swift. It judges
/// nothing. Lines marked STAND-IN replace a step the machine can't give.
@MainActor
enum AwayProbe {
    private static var app: AppDelegate!
    private static let launched = ProcessInfo.processInfo.systemUptime
    private static let setting = ProcessInfo.processInfo.environment
    private static var last = ""
    private static var beat = 0.0
    private static var firstRun: Double?
    private static var ended: Double?
    private static var stopAsked: Double?
    private static var standInDone = false

    static func start(_ delegate: AppDelegate) {
        app = delegate
        say("scene: \(setting["AWAY_SCENE"] ?? "?")")
        let timer = Timer(timeInterval: 0.05, repeats: true) { _ in MainActor.assumeIsolated { look() } }
        RunLoop.main.add(timer, forMode: .common)
    }

    private static func say(_ line: String) {
        let now = ProcessInfo.processInfo.systemUptime - launched
        print(String(format: "AWAY %.3f +%.2f s  ", Date().timeIntervalSince1970, now) + line)
        fflush(stdout)
    }

    private static func look() {
        let now = ProcessInfo.processInfo.systemUptime - launched
        let running = app.engine.isRunning
        let notices = app.appModel.notices.items.map { "\($0.subject): \($0.text)" }
        let session = running ? "runs" : app.engine.isStarting ? "is starting" : "off"
        let silences = running ? String(app.engine.silencesSource) : "-"
        let heard = running ? String(app.engine.sessionHeard) : "-"
        let parts: [String] = [
            "session \(session)",
            "asks for silence \(silences)",
            "taps \(taps())",
            "capture has had sound \(heard)",
            "AirPlay on \(app.enabledAirPlay.sorted())",
            "local on \(app.enabledLocal.sorted())",
            "notices \(notices)"
        ]
        let state = parts.joined(separator: ", ")
        if state != last || now - beat >= 10 {
            let calls = app.engine.captureCallbacks.map { String($0) } ?? "-"
            say("\(state == last ? "same" : "NOW"): \(state), capture calls \(calls)")
            last = state
            beat = now
        }
        if running, firstRun == nil { firstRun = now }
        if firstRun != nil, !running, !app.engine.isStarting, ended == nil { ended = now }
        standIn(now)
        finish(now)
    }

    private static func standIn(_ now: Double) {
        guard !standInDone, stopAsked == nil else { return }
        let kind = setting["AWAY_STAND_IN"] ?? ""
        let refuser = setting["AWAY_REFUSER"] ?? ""
        if kind == "password", firstRun == nil, now > 60 {
            standInDone = true
            say("STAND-IN: discovery listed nothing, so the receiver is put into the app's model by hand")
            app.nativeAirPlay?.model.apply(.appeared(NativeReceiver(
                id: refuser, name: "Refuser", model: "", availability: .available, reason: nil, hints: ["raop"])))
            app.refreshNativeRows()
            DispatchQueue.main.asyncAfter(deadline: .now() + 10) { MainActor.assumeIsolated { turnOff(refuser) } }
        } else if kind == "password", let firstRun, now - firstRun > 40, ended == nil,
                  app.enabledAirPlay.contains(NativeAirPlayID.app(refuser)) {
            standInDone = true
            turnOff(refuser)
        }
    }

    private static func turnOff(_ receiver: String) {
        say("STAND-IN: turn-off called by hand (the app's own, reason needs a password); no refusal arrived")
        app.turnOffNativeSpeaker(NativeAirPlayID.app(receiver), reason: .needsPassword, origin: .automatic)
    }

    private static func finish(_ now: Double) {
        let hold = Double(setting["AWAY_HOLD"] ?? "") ?? 60
        if let stopAsked {
            if now - stopAsked > 8 { done("after Stop") }
        } else if let ended {
            if now - ended > 12 { done("the session ended by itself") }
        } else if let firstRun {
            guard now - firstRun > hold else { return }
            say("STOP: the menu's Stop, after \(Int(now - firstRun)) s of session")
            stopAsked = now
            app.toggleStreaming(nil)
        } else if now > 100 {
            done("no session ever ran")
        }
    }

    private static func done(_ why: String) {
        say("END: \(why)")
        exit(0)
    }

    /// The process taps macOS lists for this process and what each does to the sound it taps.
    private static func taps() -> [String] {
        var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyTapList,
                                                 mScope: kAudioObjectPropertyScopeGlobal,
                                                 mElement: kAudioObjectPropertyElementMain)
        let system = AudioObjectID(kAudioObjectSystemObject)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(system, &address, 0, nil, &size) == noErr, size > 0 else { return [] }
        var ids = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
        guard AudioObjectGetPropertyData(system, &address, 0, nil, &size, &ids) == noErr else { return ["unreadable"] }
        return ids.prefix(Int(size) / MemoryLayout<AudioObjectID>.size).map { id in
            var wanted = AudioObjectPropertyAddress(mSelector: kAudioTapPropertyDescription,
                                                    mScope: kAudioObjectPropertyScopeGlobal,
                                                    mElement: kAudioObjectPropertyElementMain)
            var held: Unmanaged<CFTypeRef>?
            var bytes = UInt32(MemoryLayout<Unmanaged<CFTypeRef>?>.size)
            guard AudioObjectGetPropertyData(id, &wanted, 0, nil, &bytes, &held) == noErr,
                  let found = held?.takeRetainedValue() as? CATapDescription else { return "tap without a description" }
            switch found.muteBehavior {
            case .muted: return "MUTES the computer's own sound"
            case .unmuted: return "leaves the sound on"
            default: return "mute behavior \(found.muteBehavior.rawValue)"
            }
        }
    }
}
