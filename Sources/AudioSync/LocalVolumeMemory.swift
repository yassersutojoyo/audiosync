import Foundation

// A local output's own macOS volume, remembered per device UID: the level it
// last had while it played through AudioSync is set again before its first
// audio, unless the level was changed in macOS since, and the level it was
// found at is put back after its last. Only levels the user chose are ever
// written; the host does the Core Audio part.

struct LocalVolumeMemory: Equatable {
    /// The found level goes back only after the output's fade-out, which
    /// ends within 500 ms of the switch-off (S186).
    static let putBackAfterS = 0.6

    /// The level each output last had while it played through AudioSync, 0 to 1.
    private(set) var remembered: [String: Double]
    /// The level each output had when it started playing, to put back when it
    /// stops; stored, so one a crash left behind goes back at the next launch.
    private(set) var found: [String: Double]
    /// The level each output was left at when it last stopped playing; a
    /// different level at its next switch-on was set in macOS since, and wins.
    private(set) var left: [String: Double]
    /// The outputs playing through AudioSync now.
    private(set) var playing: Set<String> = []
    /// Outputs whose level couldn't be read at a start that hasn't worked yet.
    private var unread: Set<String> = []
    /// Outputs that started at the level they were found at, nothing written to them.
    private var unwritten: Set<String> = []

    init(remembered: [String: Double] = [:], found: [String: Double] = [:], left: [String: Double] = [:]) {
        self.remembered = remembered
        self.found = found
        self.left = left
    }

    /// Which of `outputs` wait with their remembered level: until the original sound is `silenced` it still plays on
    /// the outputs in `original` (`SystemMaster.Output.uids`), and that level would move it too.
    static func waiting(_ outputs: Set<String>, original: Set<String>, silenced: Bool) -> Set<String> {
        silenced ? [] : outputs.intersection(original)
    }

    /// Output `uid` starts playing; `current` is its device's level now, nil
    /// when it has no readable, settable volume. Returns the level to set
    /// before its first audio, nil to leave it as found.
    mutating func switchedOn(_ uid: String, current: Double?) -> Double? {
        guard !playing.contains(uid) else { return nil }
        playing.insert(uid)
        unwritten.remove(uid)
        guard let current else {
            unread.insert(uid)
            return nil
        }
        // One a crash left set keeps the level it had before AudioSync.
        if found[uid] == nil { found[uid] = current }
        guard let level = remembered[uid], let was = left[uid], abs(was - current) < 0.001 else {
            if Self.same(found[uid], current) { unwritten.insert(uid) }
            remembered[uid] = current
            return nil
        }
        guard abs(level - current) < 0.001 else { return level }
        if Self.same(found[uid], current) { unwritten.insert(uid) }
        return nil
    }

    /// Output `old` is listed under the new UID `new`, whose level reads
    /// `current` (S384): its remembered level follows, never louder than that,
    /// since the user may have turned it down since. `old` is let go, as any
    /// unplugged output; a found level a crash left under it stays stored.
    mutating func moved(_ old: String, to new: String, current: Double?) {
        if playing.remove(old) != nil { found[old] = nil }
        left[old] = nil
        guard let level = remembered.removeValue(forKey: old) else { return }
        remembered[new] = current.map { min(level, $0) } ?? level
        left[new] = current
    }

    /// Output `uid` started playing: a later failed reopen leaves its level alone.
    mutating func started(_ uid: String) {
        unread.remove(uid)
    }

    /// Output `uid`'s start failed: one whose level couldn't be read leaves
    /// the decision to the next start try, which may read it.
    mutating func startRefused(_ uid: String) {
        if unread.remove(uid) != nil { playing.remove(uid) }
    }

    /// Output `uid` is macOS's default and its volume is the master: the level
    /// it has is the user's, so nothing is put back or set again (S494).
    mutating func released(_ uid: String) {
        playing.remove(uid)
        unread.remove(uid)
        found[uid] = nil
        left[uid] = nil
    }

    /// The device refused the level `switchedOn` returned: it keeps its own,
    /// so there is nothing to put back.
    mutating func refused(_ uid: String) {
        found[uid] = nil
    }

    /// The device reports `level`, after a change in macOS or on the slider:
    /// while the output plays, that is the level to remember.
    mutating func reported(_ uid: String, level: Double) {
        guard playing.contains(uid), found[uid] != nil else { return }
        remembered[uid] = level
    }

    /// The user set `level` on the output's slider: remembered whether or not it plays.
    /// Off, the level the device `reads` then counts as the one AudioSync left, so a later change in macOS wins.
    mutating func chosen(_ uid: String, level: Double, reads: Double? = nil) {
        remembered[uid] = level
        if !playing.contains(uid) { left[uid] = reads }
    }

    /// Output `uid`'s found level is louder than its device `reads`, or can't be compared with it: after a Stop it goes
    /// back only `putBackAfterS` later, and not to an output that plays again (S491).
    func waits(_ uid: String, reads: Double?) -> Bool {
        guard let level = found[uid] else { return false }
        return reads.map { level - $0 >= 0.001 } ?? true
    }

    /// Output `uid`, whose device `reads` this level, is asked to stop; its put-back comes once it has faded.
    /// With the level still as found and nothing written, there is none: a move made during the fade-out is the user's.
    mutating func stopping(_ uid: String, reads: Double?) {
        guard let reads, unwritten.contains(uid), Self.same(found[uid], reads), Self.same(remembered[uid], reads) else { return }
        _ = switchedOff(uid)
    }

    /// Output `uid` stopped playing (switched off, streaming stopped or
    /// AudioSync quits): returns the level to put back, nil to leave it.
    mutating func switchedOff(_ uid: String) -> Double? {
        unread.remove(uid)
        guard playing.remove(uid) != nil else { return nil }
        left[uid] = found[uid]
        return found.removeValue(forKey: uid)
    }

    private static func same(_ level: Double?, _ now: Double) -> Bool {
        level.map { abs($0 - now) < 0.001 } ?? false
    }

    /// At launch, before anything plays: the found levels a crash left on the
    /// outputs listed now with a readable level (`current`), to put back. One
    /// whose level was changed in macOS since keeps it; an unlisted one waits.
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
