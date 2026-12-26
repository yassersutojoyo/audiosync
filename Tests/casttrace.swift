// A zone moved around the start of a Cast speaker, through one version's own CastModel; run once per version.
import CAudioSyncCore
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

    /// The start is refused after a move of the zone or the row; `later` is a row set before the speaker is switched on again.
    func playRefused(zoneTo: Double?, rowTo: Double?, later: Double?) -> Bool {
        model.startSent(tv)
        if let zoneTo { moveZone(zoneTo) }
        if let rowTo, let new = model.moveRow(tv, row: rowTo) { send(new) }
        waiting = []
        _ = model.started(tv, attempt: 0, refusal: ASC_CAST_REFUSED_CLOSED)
        var line = ["refused: row " + row()]
        if let later {
            if let new = model.moveRow(tv, row: later) { asked.append(String(format: "%.1f with no session", new * 100)) }
            line.append("row set to \(Int(later)): row " + row())
        }
        _ = model.turnOn(tv)
        model.startSent(tv)
        let handed: Double? = model.levelSet(of: tv)
        _ = model.started(tv, attempt: 1, refusal: 0)
        if let handed { level = handed }
        _ = model.apply(.started(attempt: 1, format: 0))
        report()
        line.append(String(format: "switched on again: TV %.1f, row ", level * 100) + row())
        while !waiting.isEmpty {
            level = waiting.removeFirst()
            report()
        }
        line.append(String(format: "in the end: TV %.1f, row ", level * 100) + row())
        let wanted = later ?? rowTo ?? zone * 0.6
        let follows = abs(level * 100 - wanted) < 0.1 && abs(model.rowVolume(of: tv) - wanted) < 1.1
        let moves = [zoneTo.map { "zone 50 to \(Int($0))" }, rowTo.map { "row 30 to \(Int($0))" }].compactMap { $0 }
        print("  \(follows ? "✓" : "✗") refused, " + (moves.isEmpty ? "nothing moved" : moves.joined(separator: " and ")) + ", wanted \(wanted): "
            + line.joined(separator: "; ") + "; asked for \(asked)")
        return follows
    }
}

var lost = 0
for (from, to) in [(5.0, 77.0), (77.0, 5.0)] {
    for moment in 0...3 where !Room(level: from * 0.006, zone: from).play(from: from, to: to, at: moment) { lost += 1 }
}
let refused: [(zone: Double?, row: Double?, later: Double?)] = [
    (nil, nil, nil), (77, nil, nil), (20, nil, nil), (nil, 80, nil), (nil, 10, nil), (nil, 80, 20), (nil, 10, 40), (77, nil, 10), (20, 80, 5),
]
for start in refused where !Room(level: 0.3, zone: 50).playRefused(zoneTo: start.zone, rowTo: start.row, later: start.later) { lost += 1 }
print(lost == 0 ? "THE TV FOLLOWS EVERY MOVE" : "\(lost) MOVE(S) LOST")
exit(lost == 0 ? 0 : 1)
