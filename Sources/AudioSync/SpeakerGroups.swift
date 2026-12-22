import Foundation

/// One namespace for every speaker, the core's keys (S149, S243):
/// "ap:<AirPlay app ID>" (`NativeAirPlayID`), "lc:<device UID>" and
/// "cc:<Cast device ID>" (`CastID`). The ID after the prefix may hold colons.
enum SpeakerKey {
    enum Kind: Equatable { case airplay, local, cast }

    static func make(id: String, kind: Kind) -> String {
        switch kind {
        case .airplay: return "ap:" + id
        case .local: return "lc:" + id
        case .cast: return "cc:" + id
        }
    }

    static func make(id: String, airplay: Bool) -> String { make(id: id, kind: airplay ? .airplay : .local) }

    /// Any speaker's key; nil for any other prefix.
    static func parseAny(_ key: String) -> (id: String, kind: Kind)? {
        let kinds: [(String, Kind)] = [("ap:", .airplay), ("lc:", .local), ("cc:", .cast)]
        guard let (prefix, kind) = kinds.first(where: { key.hasPrefix($0.0) }) else { return nil }
        return (String(key.dropFirst(prefix.count)), kind)
    }

    /// An AirPlay or local speaker's key, the two kinds groups and auto-connect
    /// switch; nil for a Cast key and anything else.
    static func parse(_ key: String) -> (id: String, airplay: Bool)? {
        guard let (id, kind) = parseAny(key), kind != .cast else { return nil }
        return (id, kind == .airplay)
    }

    /// The outputs the user chose, by UID, which stay listed when virtual
    /// ones are hidden (S151).
    static func chosenOutputs(on: Set<String>, autoConnect: Set<String>, zones: [SpeakerZone],
                              presets: [SpeakerPreset]) -> Set<String> {
        let keys = autoConnect.union(zones.flatMap(\.members)).union(presets.flatMap(\.members).map(\.key))
        return on.union(keys.compactMap { key in
            parse(key).flatMap { $0.airplay ? nil : $0.id }
        })
    }

    /// The key of a row by its app ID: a Cast row's "cast:<device ID>" becomes "cc:<device ID>".
    static func of(id: String, tag: SpeakerTag) -> String {
        switch tag {
        case .cast: return CastID.key(appID: id)
        case .airplay: return make(id: id, kind: .airplay)
        default: return make(id: id, kind: .local)
        }
    }
}

/// A named set of speakers switched on and off together.
struct SpeakerGroup: Codable, Equatable {
    let id: String
    var name: String
    var members: [String]       // SpeakerKey values
}

// A member that can't be read is dropped alone, not the group (S212).
extension SpeakerGroup {
    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(String.self, forKey: .id)
        name = try container.decode(String.self, forKey: .name)
        members = try container.decodeLossyList(String.self, forKey: .members)
    }
}

/// What a typed group name becomes. A blank or whitespace-only name never
/// becomes a group's name.
enum GroupName {
    /// `typed` without surrounding whitespace, or nil when nothing is left.
    static func cleaned(_ typed: String) -> String? {
        let name = typed.trimmingCharacters(in: .whitespacesAndNewlines)
        return name.isEmpty ? nil : name
    }

    /// The name for a new group: what was typed, or else the first of
    /// `numbered(2)`, `numbered(3)`… after the existing groups that no group
    /// already uses ("Group 2" when one group exists), nor `alsoTaken`.
    static func forNewGroup(typed: String, existing: [String], alsoTaken: [String] = [],
                            numbered: (Int) -> String) -> String {
        if let name = cleaned(typed) { return name }
        let taken = Set(existing + alsoTaken)
        var n = existing.count + 1
        while taken.contains(numbered(n)) { n += 1 }
        return numbered(n)
    }

    /// The name after a rename: what was typed, or else the current name.
    static func afterRename(typed: String, current: String) -> String {
        cleaned(typed) ?? current
    }
}

/// Speakers saved under the bundled engine's output IDs move to the IDs of
/// AudioSync's own sender (docs/ENGINE_SPEC.md S204).
///
/// Nothing but the ID is saved for an AirPlay speaker: no name, no address.
/// The ID is enough, because both senders name a receiver by its device ID,
/// the MAC-style address in its announcement (`<id>@<name>` of
/// `_raop._tcp`, `deviceid` of `_airplay._tcp`): the bundled engine as that
/// 48-bit number written in decimal, AudioSync's own sender as 12 uppercase
/// hex digits (docs/AIRPLAY_SPEC.md P8 to P10). A saved ID moves only once
/// discovery lists a receiver whose device ID it is, so an ID that stands
/// for something else, or for a receiver that never shows up again, stays
/// as it was, and so does every other ID and key. Once moved, an ID is gone,
/// so running the migration again changes nothing.
enum SpeakerIDMigration {
    /// What is saved by AirPlay speaker ID: the speakers switched on, their
    /// volumes, the groups, the auto-connect list, the zones (S248) and the
    /// presets (S254). The user's names and the hidden entries are kept by
    /// speaker key, which holds the ID.
    struct Saved: Equatable {
        var enabledAirPlay: Set<String>
        var airplayVolumes: [String: Double]
        var groups: [SpeakerGroup]
        var autoConnect: Set<String>
        var zones: [SpeakerZone] = []
        var presets: [SpeakerPreset] = []
        var names = SpeakerNames()
        var hidden = HiddenSpeakers()
        /// What is saved by local output UID, which a moved output takes along (S384).
        var enabledLocal: Set<String> = []
        var localVolumes: [String: Double] = [:]
        var localOffsets: [String: Double] = [:]
    }

    /// The largest device ID: six bytes.
    static let maxDeviceID: UInt64 = 0xFFFF_FFFF_FFFF

    /// The device ID a bundled-engine output ID stands for: decimal digits
    /// exactly as the engine writes the number (no sign, space or leading
    /// zero), from 1 to `maxDeviceID`; nil for anything else.
    static func deviceID(engineID: String) -> UInt64? {
        guard let number = UInt64(engineID), (1...maxDeviceID).contains(number),
              String(number) == engineID else { return nil }
        return number
    }

    /// The device ID of a native receiver ID: 12 hex digits; nil for a
    /// receiver without one ("raop:<instance>", "airplay:<instance>").
    static func deviceID(receiverID: String) -> UInt64? {
        guard receiverID.count == 12, receiverID.allSatisfy(\.isHexDigit),
              let number = UInt64(receiverID, radix: 16), number >= 1 else { return nil }
        return number
    }

    /// The new app ID (`NativeAirPlayID.app`) for each saved bundled-engine
    /// ID that is the device ID of one of `receivers` (the native sender's
    /// receiver IDs).
    static func renames(_ saved: Saved, receivers: [String]) -> [String: String] {
        var byDevice: [UInt64: String] = [:]
        for receiver in receivers {
            if let device = deviceID(receiverID: receiver) { byDevice[device] = receiver }
        }
        guard !byDevice.isEmpty else { return [:] }
        var ids = saved.enabledAirPlay.union(saved.airplayVolumes.keys)
        let keys = saved.autoConnect.union(saved.groups.flatMap(\.members)).union(saved.zones.flatMap(\.members))
            .union(saved.presets.flatMap { $0.members.map(\.key) }).union(saved.names.custom.keys)
            .union(saved.hidden.entries.map(\.key))
        for key in keys {
            if let (id, airplay) = SpeakerKey.parse(key), airplay { ids.insert(id) }
        }
        var renames: [String: String] = [:]
        for id in ids {
            if let device = deviceID(engineID: id), let receiver = byDevice[device] {
                renames[id] = NativeAirPlayID.app(receiver)
            }
        }
        return renames
    }

    /// `saved` with every ID in `renames` replaced, as an ID and inside
    /// AirPlay speaker keys. A volume already saved under the new ID wins
    /// over the old one, a group that already lists the new key drops the
    /// old one, and so does every zone once any zone holds the new key
    /// (one zone per speaker, S245); groups and zones keep their order.
    /// A name or hidden entry moves too, one already under the new key winning.
    static func apply(_ renames: [String: String], to saved: Saved) -> Saved {
        guard !renames.isEmpty else { return saved }
        func renamed(_ id: String) -> String { renames[id] ?? id }
        var keys: [String: String] = [:]
        for (old, new) in renames {
            keys[SpeakerKey.make(id: old, airplay: true)] = SpeakerKey.make(id: new, airplay: true)
        }
        var out = movingKeys(keys, in: saved)
        out.enabledAirPlay = Set(saved.enabledAirPlay.map(renamed))
        out.names = keys.keys.sorted().reduce(saved.names) { $0.movingKey($1, to: keys[$1] ?? $1) }
        out.hidden.migrate(airPlay: renames)
        var volumes = saved.airplayVolumes.filter { renames[$0.key] == nil }
        for (old, new) in renames {
            if volumes[new] == nil, let volume = saved.airplayVolumes[old] { volumes[new] = volume }
        }
        out.airplayVolumes = volumes
        return out
    }

    /// `saved` once a browse found the Cast device added by address as
    /// `old` under the device ID `new`: its key moves as in `apply`, and so
    /// do its name and hidden entry, a record the new key has already
    /// winning (S341).
    static func castIdentified(_ old: String, as new: String, in saved: Saved) -> Saved {
        var out = movingKeys([CastID.key(old): CastID.key(new)], in: saved)
        out.names = saved.names.movingKey(CastID.key(old), to: CastID.key(new))
        out.hidden.move(CastID.app(old), to: CastID.app(new))
        return out
    }

    /// The gone output whose settings each output of `appeared` takes, by
    /// its new UID: macOS can list a USB device plugged into another port
    /// under another UID (S384). The new UID must be missing from `seen`
    /// (the outputs listed earlier in this run), have nothing set, and be the
    /// only one of `appeared` with its name and transport; exactly one output
    /// of `seen` with that name and transport must be missing from `listed`,
    /// and have something set or be in `met`, so its new UID isn't new (S515).
    static func movedOutputs(appeared: [AudioDevices.Device], seen: [String: AudioDevices.Device],
                             listed: Set<String>, saved: Saved, met: Set<String> = []) -> [String: String] {
        var moves: [String: String] = [:]
        for device in appeared where seen[device.uid] == nil && !keepsAnything(local: device.uid, in: saved) {
            let twin = { (other: AudioDevices.Device) in
                other.name == device.name && other.transport == device.transport
            }
            let gone = seen.values.filter { !listed.contains($0.uid) && twin($0) }
            if appeared.filter(twin).count == 1, gone.count == 1,
               keepsAnything(local: gone[0].uid, in: saved) || met.contains(SpeakerKey.make(id: gone[0].uid, kind: .local)) {
                moves[device.uid] = gone[0].uid
            }
        }
        return moves
    }

    /// `saved` with what was set for local output `old` moved to `new`, which has nothing set (S384).
    static func localMoved(_ old: String, as new: String, in saved: Saved) -> Saved {
        let (oldKey, newKey) = (SpeakerKey.make(id: old, kind: .local), SpeakerKey.make(id: new, kind: .local))
        var out = movingKeys([oldKey: newKey], in: saved)
        out.names = saved.names.movingKey(oldKey, to: newKey)
        out.hidden.move(oldKey, to: newKey)
        if out.enabledLocal.remove(old) != nil { out.enabledLocal.insert(new) }
        let volume = out.localVolumes.removeValue(forKey: old)
        let offset = out.localOffsets.removeValue(forKey: old)
        out.localVolumes[new] = volume
        out.localOffsets[new] = offset
        return out
    }

    private static func keepsAnything(local uid: String, in saved: Saved) -> Bool {
        let key = SpeakerKey.make(id: uid, kind: .local)
        let byUID = saved.enabledLocal.contains(uid) || saved.localVolumes.keys.contains(uid)
            || saved.localOffsets.keys.contains(uid)
        let byKey = saved.autoConnect.contains(key) || saved.groups.contains { $0.members.contains(key) }
            || saved.zones.contains { $0.members.contains(key) }
            || saved.presets.flatMap(\.members).contains { $0.key == key }
        return byUID || byKey || saved.names.renamed(key: key) != nil || saved.hidden.contains(key)
    }

    /// `saved` with every key in `keys` replaced by its value in
    /// auto-connect, groups, zones and presets, by `apply`'s rules.
    private static func movingKeys(_ keys: [String: String], in saved: Saved) -> Saved {
        func renamedKey(_ key: String) -> String { keys[key] ?? key }
        var out = saved
        out.autoConnect = Set(saved.autoConnect.map(renamedKey))
        out.groups = saved.groups.map { group in
            var copy = group
            copy.members = []
            for member in group.members {
                let key = renamedKey(member)
                // Already listed under the new key: the old one goes.
                if key != member, group.members.contains(key) || copy.members.contains(key) { continue }
                copy.members.append(key)
            }
            return copy
        }
        let zoneKeys = Set(saved.zones.flatMap(\.members))
        var taken = Set<String>()
        out.zones = saved.zones.map { zone in
            var copy = zone
            copy.members = []
            copy.memberNames = nil
            for member in zone.members {
                let key = renamedKey(member)
                if key != member, zoneKeys.contains(key) { continue }
                guard taken.insert(key).inserted else { continue }
                copy.members.append(key)
                // The kept name moves with its key (S286).
                if let name = zone.memberNames?[member] {
                    if copy.memberNames == nil { copy.memberNames = [:] }
                    copy.memberNames?[key] = name
                }
            }
            return copy
        }
        // A preset already holding the new key keeps it, as a group does (S254).
        out.presets = saved.presets.map { preset in
            keys.keys.sorted().reduce(preset) { preset, old in preset.renamingKey(old, to: keys[old] ?? old) }
        }
        return out
    }

    /// `apply(renames(saved, receivers:), to: saved)`.
    static func migrate(_ saved: Saved, receivers: [String]) -> Saved {
        apply(renames(saved, receivers: receivers), to: saved)
    }
}
