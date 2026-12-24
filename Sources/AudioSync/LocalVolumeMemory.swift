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
    /// The level each output read as its start set another, until it reads any other.
    private var unseen: [String: Double] = [:]

    init(remembered: [String: Double] = [:], found: [String: Double] = [:], left: [String: Double] = [:]) {
        self.remembered = remembered
        self.found = found
        self.left = left
    }

    /// Output `uid` starts playing; `current` is its device's level now, nil
    /// when it has no readable, settable volume. Returns the level to set
    /// before its first audio, nil to leave it as found.
    mutating func switchedOn(_ uid: String, current: Double?) -> Double? {
        guard !playing.contains(uid) else { return nil }
        playing.insert(uid)
        unseen[uid] = nil
        guard let current else {
            unread.insert(uid)
            return nil
        }
        // One a crash left set keeps the level it had before AudioSync.
        if found[uid] == nil { found[uid] = current }
        guard let level = remembered[uid], let was = left[uid], abs(was - current) < 0.001 else {
            remembered[uid] = current
            return nil
        }
        guard abs(level - current) >= 0.001 else { return nil }
        unseen[uid] = current
        return level
    }

    /// Output `old` is listed under the new UID `new`, whose level reads
    /// `current` (S384): its remembered level follows; a found level owed to
    /// `old` stays stored under it.
    mutating func moved(_ old: String, to new: String, current: Double?) {
        left[old] = nil
        guard let level = remembered.removeValue(forKey: old) else { return }
        remembered[new] = level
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

    /// Output `uid` plays from the level SystemMaster keeps for it, so none is put back or set again here (S529).
    mutating func followsMaster(_ uid: String) {
        playing.insert(uid)
        unread.remove(uid)
        found[uid] = nil
        left[uid] = nil
    }

    /// The device refused the level `switchedOn` returned: it keeps its own,
    /// so there is nothing to put back.
    mutating func refused(_ uid: String) {
        unseen[uid] = nil
        found[uid] = nil
    }

    /// The device reports `level`, after a change in macOS or on the slider:
    /// while the output plays, that is the level to remember, but not the one from before a start set another.
    mutating func reported(_ uid: String, level: Double) {
        if let before = unseen[uid], abs(before - level) < 0.001 { return }
        guard playing.contains(uid), found[uid] != nil else { return }
        unseen[uid] = nil
        remembered[uid] = level
    }

    /// The level the last start of output `uid` set, while the output still read another as it last played.
    func setUnseen(_ uid: String) -> Double? { unseen[uid] == nil ? nil : remembered[uid] }

    /// The user set `level` on the output's slider: remembered whether or not it plays.
    /// Off, the level the device `reads` then counts as the one AudioSync left, so a later change in macOS wins.
    mutating func chosen(_ uid: String, level: Double, reads: Double? = nil) {
        remembered[uid] = level
        if !playing.contains(uid) { left[uid] = reads }
    }

    /// Output `uid` stopped playing (switched off, streaming stopped or
    /// AudioSync quits): returns the level to put back, nil to leave it.
    mutating func switchedOff(_ uid: String) -> Double? {
        unread.remove(uid)
        unseen[uid] = nil
        guard playing.remove(uid) != nil else { return nil }
        left[uid] = found[uid]
        return found.removeValue(forKey: uid)
    }

    /// At launch, before anything plays: the found levels a crash left on the
    /// outputs listed now with a readable level (`current`), to put back. One
    /// whose level was changed in macOS since keeps it; an unlisted one waits.
    /// One that reads its found level got it back just before the end: its
    /// remembered level stays, but not a louder one, which may be older than
    /// the last one set.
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
                remembered[uid] = abs(level - now) < 0.001 ? min(remembered[uid] ?? now, now) : now
            }
        }
        return back
    }
}
