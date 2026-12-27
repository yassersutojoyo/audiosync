import AppKit
import AVFoundation

/// Presses the menu's Stop 10 s into the session, or STOP_IN_START seconds into
/// a start that hasn't got there, and prints the main thread's heartbeat.
/// It makes no audio call of its own and is copied beside the app's sources on
/// the CI Mac only.
@MainActor
enum StopProbe {
    private static var app: AppDelegate!
    private static let stopInStart =
        ProcessInfo.processInfo.environment["STOP_IN_START"].flatMap(Double.init) ?? 200
    private static var startedAt: Double?
    private static var ranAt: Double?
    private static var stopped = false
    private static var last = ProcessInfo.processInfo.systemUptime
    private static var printed = ProcessInfo.processInfo.systemUptime
    private static var longest = 0.0

    static func start(_ delegate: AppDelegate) {
        app = delegate
        // Reads macOS's answer so far; it asks nobody.
        say("LAUNCHED microphone permission \(AVCaptureDevice.authorizationStatus(for: .audio).rawValue)"
            + " (0 not asked, 1 restricted, 2 denied, 3 allowed)")
        let timer = Timer(timeInterval: 0.1, repeats: true) { _ in MainActor.assumeIsolated { look() } }
        RunLoop.main.add(timer, forMode: .common)
    }

    private static func say(_ line: String) {
        print(String(format: "%.2f ", ProcessInfo.processInfo.systemUptime) + line)
        fflush(stdout)
    }

    private static func look() {
        let now = ProcessInfo.processInfo.systemUptime
        longest = max(longest, now - last)
        last = now
        let running = app.engine.isRunning
        let session = running ? "runs" : app.engine.isStarting ? "starting" : "off"
        if now - printed >= 1 {
            say("BEAT session \(session), longest pause \(String(format: "%.1f", longest)) s")
            printed = now
            longest = 0
        }
        if app.engine.isStarting, startedAt == nil {
            startedAt = now
            say("STARTING")
        }
        if running, ranAt == nil {
            ranAt = now
            say("RUNS")
        }
        let inSession = ranAt.map { now - $0 > 10 } ?? false
        let stuck = ranAt == nil && (startedAt.map { now - $0 > stopInStart } ?? false)
        if !stopped, inSession || stuck {
            stopped = true
            let calls = app.engine.captureCallbacks.map { String($0) } ?? "none"
            say("STOP session \(session), the switch shows \(app.streamingShown ? "on" : "off"), capture calls \(calls)")
            app.toggleStreaming(nil)
        }
    }
}
