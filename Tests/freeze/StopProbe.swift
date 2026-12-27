import AppKit

/// Presses On in the menu 10 s after the launch (START=press) or leaves the
/// start to auto-connect (START=auto), presses Stop STOP_IN_START seconds into
/// the start and prints every pause of the main thread over 1 s. It makes no
/// audio call and is copied beside the app's sources on the CI Mac only.
@MainActor
enum StopProbe {
    private static var app: AppDelegate!
    private static let given = ProcessInfo.processInfo.environment
    private static let stopInStart = given["STOP_IN_START"].flatMap(Double.init) ?? 20
    private static let presses = given["START"] == "press"
    private static let launched = ProcessInfo.processInfo.systemUptime
    private static var startedAt: Double?
    private static var stopped = false
    private static var last = ProcessInfo.processInfo.systemUptime
    private static var printed = 0.0

    static func start(_ delegate: AppDelegate) {
        app = delegate
        _ = launched
        mark("LAUNCHED")
        let timer = Timer(timeInterval: 0.1, repeats: true) { _ in MainActor.assumeIsolated { look() } }
        RunLoop.main.add(timer, forMode: .common)
    }

    /// One line with its time, from any thread.
    nonisolated static func mark(_ what: String) {
        let line = String(format: "%.2f ", ProcessInfo.processInfo.systemUptime) + what + "\n"
        FileHandle.standardOutput.write(Data(line.utf8))
    }

    private static func look() {
        let now = ProcessInfo.processInfo.systemUptime
        if now - last > 1 { mark("PAUSE \(String(format: "%.2f %.2f", last, now))") }
        last = now
        if now - printed >= 0.5 {
            mark("BEAT")
            printed = now
        }
        if startedAt == nil {
            if app.engine.isStarting || app.engine.isRunning {
                startedAt = now
                mark("STARTING")
            } else if presses, now - launched > 10 {
                startedAt = now
                mark("ON pressed")
                app.toggleStreaming(nil)
                mark("ON returned, the switch shows \(app.streamingShown ? "on" : "off")")
            }
        }
        if let startedAt, now - startedAt > stopInStart, !stopped {
            stopped = true
            let state = app.engine.isRunning ? "runs" : app.engine.isStarting ? "starting" : "off"
            mark("STOP pressed, session \(state)")
            if app.streamingShown { app.toggleStreaming(nil) }
            mark("STOP returned")
        }
        // The checks above can hold the main thread themselves.
        let after = ProcessInfo.processInfo.systemUptime
        if after - now > 1 { mark("PAUSE \(String(format: "%.2f %.2f", now, after))") }
        last = after
    }
}
