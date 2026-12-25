import CoreAudio
import CryptoKit
import Foundation

/// What a volume position of a Mac's built-in speakers sounds like, where the output's two dB readings disagree (S521).
struct SpeakerCurve {
    /// What must hold for the points to count: `hw.model`, macOS's major version and the speakers' tuning files, which
    /// are only hashed.
    let model: String
    let macOS: Int
    let tuning: [(file: String, sha256: String)]
    let source: UInt32
    let range: ClosedRange<Double>
    /// The dB, the position the device turns it into, and the one it turns into that dB.
    let readings: [(db: Double, inverse: Double, position: Double)]
    /// Logged, straight in dB in between; the lowest first.
    let points: [(position: Double, db: Double)]

    /// How far under its target a fold aims, since the line between two points is assumed.
    static let margin = 0.5

    static let verified = [
        // Logged from macOS's audio service on 25 Dec 2026, macOS 27.2.1.
        SpeakerCurve(
            model: "Mac16,12", macOS: 27,
            tuning: [("/System/Library/Audio/Tunings/AID37/DSP/Strips/builtin_speaker_out_general.austrip",
                      "e00d739a98d7b99dff22481204e45e2da9389c0a929cf712e5695f679c542723"),
                     ("/System/Library/Audio/Tunings/AID37/DSP/Graphs/builtin_speaker_out.dspg",
                      "beef30a81c1867547bd20a7aea269efc0f21e97b4c0ea7b99313b29c0aa5e030")],
            source: 0x6973_706B,   // 'ispk'
            range: -63.5...0,
            readings: [(-47.625, 0.0625, 0.25), (-31.75, 0.25, 0.5), (-15.875, 0.5625, 0.75)],
            points: [(0.06, -47.61), (0.12, -38.55), (0.19, -29.59), (0.25, -25.78), (0.27174, -24.62), (0.3125, -22.44),
                     (0.375, -20.09), (0.4375, -16.99), (0.5, -15.22), (0.5625, -13.06), (0.625, -11.45), (0.6875, -10.07)]),
    ]

    /// Names the curve in what is saved.
    var key: String { ([model] + tuning.map(\.sha256)).joined(separator: " ") }

    /// The positions between the lowest and the highest point.
    func isLogged(_ position: Double) -> Bool { position >= points[0].position && position <= points[points.count - 1].position }

    func db(at position: Double) -> Double { Self.along(positions, dbs, position) }
    func position(of db: Double) -> Double { Self.along(dbs, positions, db) }

    // Outside the points a straight line to the range's ends, so nothing jumps at the last one.
    private var positions: [Double] { [0] + points.map(\.position) + [1] }
    private var dbs: [Double] { [range.lowerBound] + points.map(\.db) + [range.upperBound] }

    /// The y of `x` on the line through the points `xs` and `ys`.
    private static func along(_ xs: [Double], _ ys: [Double], _ x: Double) -> Double {
        let next = max(1, xs.firstIndex { $0 >= x } ?? xs.count - 1)
        let part = (min(max(x, xs[next - 1]), xs[next]) - xs[next - 1]) / (xs[next] - xs[next - 1])
        return ys[next - 1] + part * (ys[next] - ys[next - 1])
    }

    /// The check this Mac fails, nil when the curve was logged on one like it.
    func mismatch(on mac: SystemVolumeAccess) -> String? {
        if mac.model != model { return "model" }
        if mac.macOS.majorVersion != macOS { return "macOS version" }
        return tuning.first { mac.sha256(ofFile: $0.file) != $0.sha256 }.map { "tuning file " + ($0.file as NSString).lastPathComponent }
    }

    /// The check `output` fails, nil when it is the speakers the curve was logged for.
    func mismatch(of output: SystemMaster.Output, _ element: AudioObjectPropertyElement, range: ClosedRange<Double>?,
                  on mac: SystemVolumeAccess) -> String? {
        let kind = mac.kind(output.device)
        guard let transport = kind.transport, transport == kAudioDeviceTransportTypeBuiltIn, output.source == source,
              CalibrationFlow.leftOut(transport: transport, terminal: kind.terminal, dataSource: output.source,
                                      name: output.name) != .headphones else { return "built-in speakers" }
        if range != self.range { return "range" }
        let matches = readings.allSatisfy {
            guard let inverse = mac.position(of: $0.db, output.device, element),
                  let db = mac.db(at: $0.position, output.device, element) else { return false }
            return abs(inverse - $0.inverse) <= 0.001 && abs(db - $0.db) <= 0.05
        }
        return matches ? nil : "readings"
    }
}

extension CoreAudioDeviceVolumeAccess {
    var model: String {
        var size = 0
        guard sysctlbyname("hw.model", nil, &size, nil, 0) == 0, size > 0 else { return "" }
        var name = [CChar](repeating: 0, count: size)
        guard sysctlbyname("hw.model", &name, &size, nil, 0) == 0 else { return "" }
        return String(cString: name)
    }

    var macOS: OperatingSystemVersion { ProcessInfo.processInfo.operatingSystemVersion }

    func sha256(ofFile path: String) -> String? {
        FileManager.default.contents(atPath: path).map { SHA256.hash(data: $0).map { String(format: "%02x", $0) }.joined() }
    }
}
