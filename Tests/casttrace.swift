// A zone moved around the start of a Cast speaker, through one version's own CastModel; run once per version.
import Foundation

let tv = "0123456789abcdef0123456789abcdef"

/// The TV and the sender's queue: the level its start was handed first, then each level asked for, in order.
final class Room {
    var model = CastModel()
    var level: Double
    var waiting: [Double] = [], asked: [String] = [], asks: UInt64 = 0
    var zone: Double
    init(level: Double, zone: Double) {
        (self.level, self.zone) = (level, zone)
        _ = model.apply(.appeared(CastDevice(id: tv, name: "TV"), offsetMs: nil))
        _ = model.setZones([tv: zone])
        _ = model.setVolume(tv, position: 60)
        _ = model.turnOn(tv)
    }
    func send(_ new: Double) {
        asks += 1
        model.volumeAsked(send: model.sends, ask: asks)
        waiting.append(new)
        asked.append(String(format: "%.1f", new * 100))
    }
    func moveZone(_ to: Double) {
        zone = to
        if let new = model.setZones([tv: to]) { send(new) }
    }
    func report() {
        if case .setVolume(let new)? = model.apply(.volume(attempt: 1, CastVolume(level: level, muted: false, fixed: false))) { send(new) }
    }
    func row() -> String { String(format: "%.0f", model.rowVolume(of: tv)) }
    /// How loud the TV stands and what its row shows, after each step.
    func play(from: Double, to: Double, at moment: Int) -> Bool {
        var line: [String] = []
        func look(_ what: String) { line.append(what + String(format: ": TV %.1f, row ", level * 100) + row()) }
        if moment == 0 { moveZone(to) }
        look("before the start")
        model.startSent(tv)
        let handed: Double? = model.levelSet(of: tv)
        if moment == 1 { moveZone(to) }
        look("the start handed over")
        _ = model.started(tv, attempt: 1, refusal: 0)
        if moment == 2 { moveZone(to) }
        look("the start answered")
        if let handed { level = handed }
        _ = model.apply(.started(attempt: 1, format: 0))
        report()
        look("its first report")
        if moment == 3 { moveZone(to) }
        while !waiting.isEmpty {
            level = waiting.removeFirst()
            report()
        }
        look("in the end")
        let wanted = zone * 0.6
        let follows = abs(level * 100 - wanted) < 0.1 && abs(model.volume(of: tv) - 60) < 0.1
        let moments = ["before the start", "while the start is handed over", "right after the start is answered", "after the first report"]
        print("  \(follows ? "✓" : "✗") zone \(Int(from)) to \(Int(to)) \(moments[moment]), wanted \(wanted): " + line.joined(separator: "; ")
            + "; asked for \(asked)" + String(format: "; own level %.1f of 60", model.volume(of: tv)))
        return follows
    }
}

var lost = 0
for (from, to) in [(5.0, 77.0), (77.0, 5.0)] {
    for moment in 0...3 where !Room(level: from * 0.006, zone: from).play(from: from, to: to, at: moment) { lost += 1 }
}
print(lost == 0 ? "THE TV FOLLOWS EVERY MOVE" : "\(lost) MOVE(S) LOST")
exit(lost == 0 ? 0 : 1)
