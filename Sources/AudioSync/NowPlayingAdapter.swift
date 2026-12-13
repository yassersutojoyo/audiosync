import Foundation

/// Reads and drives the player macOS lists as now playing, for players other than Spotify and Music,
/// through the bundled mediaremote-adapter (vendor/mediaremote-adapter, BSD-3-Clause): /usr/bin/perl may
/// use the MediaRemote framework, which macOS no longer lets AudioSync use itself.
struct NowPlayingAdapter {
    let script: URL
    let framework: URL

    /// The app's copy; nil when the bundle lacks it, as a `swift build` binary does, which leaves the
    /// card to Spotify and Music.
    static func bundled(_ bundle: Bundle = .main) -> NowPlayingAdapter? {
        guard let resources = bundle.resourceURL, let frameworks = bundle.privateFrameworksURL else { return nil }
        return locate(script: resources.appendingPathComponent("mediaremote-adapter.pl"),
                      framework: frameworks.appendingPathComponent("MediaRemoteAdapter.framework"))
    }

    static func locate(script: URL, framework: URL) -> NowPlayingAdapter? {
        let files = FileManager.default
        guard files.isReadableFile(atPath: script.path),
              files.fileExists(atPath: framework.appendingPathComponent("MediaRemoteAdapter").path)
        else { return nil }
        return NowPlayingAdapter(script: script, framework: framework)
    }

    /// MediaRemote's command numbers, as the adapter's `supportedCommands` lists them.
    static let play = 0, pause = 1, togglePlayPause = 2, nextTrack = 4, previousTrack = 5

    /// The player in a `get` run's output, and its cover's bytes. Only the line starting with "{" is
    /// the reading: the adapter writes warnings too, such as one for a live stream's inf duration,
    /// which it then leaves out. Lines end at "\n" only: the JSON leaves U+2028, U+2029 and U+0085 in a title raw.
    static func reading(_ output: String, readAt: TimeInterval,
                        appName: (String) -> String) -> (track: NowPlayingMonitor.Track, art: Data?)? {
        guard let line = output.split(separator: "\n").last(where: { $0.hasPrefix("{") }),
              let info = (try? JSONSerialization.jsonObject(with: Data(line.utf8))) as? [String: Any],
              let reported = info["bundleIdentifier"] as? String,
              let title = info["title"] as? String, !title.isEmpty,
              let playing = info["playing"] as? Bool
        else { return nil }
        // A web page plays through a WebKit helper; its parent is the browser.
        let bundleID = info["parentApplicationBundleIdentifier"] as? String ?? reported
        var position: NowPlayingMonitor.Position?
        if let length = info["duration"] as? Double, length.isFinite, length > 0,
           let elapsed = info["elapsedTimeNow"] as? Double, elapsed.isFinite {
            position = NowPlayingMonitor.Position(elapsed: min(max(0, elapsed), length), length: length,
                                                  readAt: readAt, playing: playing)
        }
        let listed = info["supportedCommands"] as? [[String: Any]] ?? []
        let commands = Set(listed.compactMap { $0["enabled"] as? Bool == false ? nil : $0["id"] as? Int })
        var track = NowPlayingMonitor.Track(bundleID: bundleID, appName: appName(bundleID), title: title,
                                            artist: info["artist"] as? String ?? "",
                                            album: info["album"] as? String ?? "", isPlaying: playing,
                                            artwork: nil, position: position, playerState: playing,
                                            songID: info["contentItemIdentifier"] as? String ?? "")
        track.commands = commands
        let art = (info["artworkData"] as? String).flatMap { Data(base64Encoded: $0) }
        return (track, art)
    }

    /// The command number that does `command` on a player read through the adapter; nil for a
    /// scripted player or a command the player doesn't take.
    static func commandID(_ command: NowPlayingMonitor.Command, of track: NowPlayingMonitor.Track) -> Int? {
        guard let commands = track.commands else { return nil }
        let id: Int
        switch command {
        case .playPause:
            id = commands.contains(togglePlayPause) ? togglePlayPause : track.isPlaying ? pause : play
        case .play: id = play
        case .next: id = nextTrack
        case .previous: id = previousTrack
        case .shuffle, .repeatMode: return nil
        }
        return commands.contains(id) ? id : nil
    }

    /// When a reading asks for the cover: once per item, with two more tries for a cover the player
    /// hadn't loaded yet, and never once it is cached.
    struct ArtTries {
        static let limit = 3
        private var key: String?
        private var tries = 0

        mutating func wants(_ key: String, cached: Bool) -> Bool {
            guard !cached else { return false }
            if key != self.key { (self.key, tries) = (key, 0) }
            guard tries < Self.limit else { return false }
            tries += 1
            return true
        }
    }

    /// What the adapter printed for `arguments`; nil when it failed or ran past `timeout`.
    /// Scripts queue: it waits for the adapter.
    func run(_ arguments: [String], timeout: TimeInterval = 3) -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/perl")
        process.arguments = [script.path, framework.path] + arguments
        let out = Pipe()
        process.standardOutput = out
        process.standardError = FileHandle.nullDevice
        do { try process.run() } catch { return nil }
        let stop = DispatchWorkItem { if process.isRunning { process.terminate() } }
        DispatchQueue.global().asyncAfter(deadline: .now() + timeout, execute: stop)
        // Read before waiting: a cover is larger than the pipe's buffer.
        let data = out.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        stop.cancel()
        guard process.terminationStatus == 0, process.terminationReason == .exit else { return nil }
        return String(decoding: data, as: UTF8.self)
    }
}
