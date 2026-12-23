import AppKit
import CAudioSyncCore
import ServiceManagement

// Zones, auto-connect and the login item.

extension AppDelegate {

    // MARK: - Zones

    /// A zone or preset member as the windows, a click on its zone and a
    /// recall see it.
    struct ZoneMemberState {
        let key: String
        let kind: SpeakerKey.Kind
        /// The row's ID: a device UID, a native AirPlay ID or "cast:<device ID>".
        let appID: String
        var facts: ZoneMemberFacts
        /// Listed now, hidden or not.
        var found = false
        /// The receiver ID of the stereo pair or home theater it plays as part of.
        var target: String? = nil
        var waiting = false
        /// On, but left to another device or in standby, so a pick starts it (S482).
        var yielded = false
    }

    /// Hide Speaker keeps a Cast speaker under its app ID, every other one
    /// under its speaker key.
    func isHidden(_ key: String) -> Bool { hiddenSpeakers.contains(CastID.app(key: key) ?? key) }

    func memberState(_ key: String) -> ZoneMemberState? {
        guard let (id, kind) = SpeakerKey.parseAny(key) else { return nil }
        let hidden = isHidden(key)
        switch kind {
        case .local:
            let found = localDevices[id] != nil && localOrder.contains(id)
            return ZoneMemberState(key: key, kind: kind, appID: id,
                                   facts: ZoneMemberFacts(kind: .local, listed: !hidden && found,
                                                          on: enabledLocal.contains(id)),
                                   found: found)
        case .cast:
            let found = castModel.devices[id] != nil && castModel.rows.contains(id)
            return ZoneMemberState(key: key, kind: kind, appID: CastID.app(id),
                                   facts: ZoneMemberFacts(kind: .cast, listed: !hidden && found, on: castModel.enabled == id,
                                                          busy: castModel.cantStartNow(id)),
                                   found: found,
                                   yielded: castModel.enabled == id && castModel.taken && castModel.away == nil)
        case .airplay:
            let on = enabledAirPlay.contains(id)
            // Rows left from before the sender stopped aren't shown (`AppModel.shownAirPlay`).
            let found = !nativeStarts.stopped && airplayOrder.contains(id)
            let listed = !hidden && found
            let model = nativeAirPlay?.model
            let receiver = NativeAirPlayID.receiver(id)
            let isTarget = receiver.map { NativeTarget.kind($0) != nil } ?? false
            let overAirPlay2 = receiver.map { model?.reachedOverAirPlay2($0) == true } ?? false
            // The AirPlay 2 flag keeps the path on (S246, S312).
            let airPlay2On = asc_airplay2_auto()
                || AppSettings.airPlay2On(environment: ProcessInfo.processInfo.environment)
            // A member its target holds leaves the rows; the target's row stands for it.
            let target = listed ? nil : receiver.flatMap { model?.holdingTarget($0, on: on) }
            let facts = ZoneMemberFacts(kind: isTarget || overAirPlay2 ? .airplay2 : .airplay, listed: listed, on: on,
                                        needsAirPlay2: ZoneMemberFacts.airPlay2Missing(target: isTarget, found: found, airPlay2On: airPlay2On),
                                        inTarget: target != nil)
            return ZoneMemberState(key: key, kind: kind, appID: id, facts: facts, found: found, target: target,
                                   waiting: receiver.map { model?.isWaiting($0) == true } ?? false,
                                   yielded: on && receiver.map { model?.taken.contains($0) == true } ?? false)
        }
    }

    /// What outside zone `keys` a click on it has to respect: a Cast speaker
    /// that is on, and an AirPlay 2 speaker that plays (S246, P169).
    private func zoneSituation(_ keys: Set<String>) -> (castOnElsewhere: Bool, airPlay2PlayingElsewhere: Bool) {
        let castElsewhere = castModel.enabled.map { !keys.contains(CastID.key($0)) && castModel.away == nil } ?? false
        guard engine.isRunning, let model = nativeAirPlay?.model else { return (castElsewhere, false) }
        let airPlay2Elsewhere = enabledAirPlay.contains(where: { id in
            guard !keys.contains(SpeakerKey.make(id: id, kind: .airplay)),
                  let receiver = NativeAirPlayID.receiver(id) else { return false }
            return model.reachedOverAirPlay2(receiver) && !model.isWaiting(receiver)
        })
        return (castElsewhere, airPlay2Elsewhere)
    }

    private func clickPlan(_ members: [ZoneMemberState], keys: [String], streaming: Bool) -> ZoneClick.Action {
        let situation = zoneSituation(Set(keys))
        return ZoneClick.plan(members.map(\.facts), streaming: streaming, castOnElsewhere: situation.castOnElsewhere,
                              airPlay2PlayingElsewhere: situation.airPlay2PlayingElsewhere).action
    }

    /// A click on zone `id`, carried out as the core plans it (S246, S247):
    /// present members only, at most one Cast speaker, and every AirPlay 2
    /// member on, even one that waits for the AirPlay 2 place. The members in
    /// `keepOff` (a phone's click: they ask for a code) count as not listed
    /// and get a notice each when the zone turns on (S257).
    func toggleZone(_ id: String, keepingOff keepOff: [String] = [], origin: StartOrigin = .user) {
        calibrateZoneClicked()   // before the guard: a click that switches nothing ends a run too (S240)
        guard let zone = zones.first(where: { $0.id == id }) else { return }
        let members = zone.members.compactMap(memberState).map { member -> ZoneMemberState in
            var member = member
            if keepOff.contains(member.key) { member.facts.listed = false }
            return member
        }
        let situation = zoneSituation(Set(zone.members))
        let plan = ZoneClick.plan(members.map(\.facts), streaming: engine.isRunning,
                                  castOnElsewhere: situation.castOnElsewhere,
                                  airPlay2PlayingElsewhere: situation.airPlay2PlayingElsewhere)
        let turnOn: Bool
        switch plan.action {
        case .nothing: return
        case .turnOn, .start: turnOn = true
        case .turnOff: turnOn = false
        }
        DebugTrace.log("[AudioSync] the user switched zone \"\(zone.name)\" \(turnOn ? "on" : "off")")
        if turnOn { postPairFirst(keepOff.filter { zone.members.contains($0) }) }
        let running = engine.isRunning
        var attempts: [String] = []   // AirPlay members this click turns on
        for (member, step) in zip(members, plan.steps) {
            // Saved as on, a Cast member the click switches off or passes over would turn on once listed (C112).
            if !member.facts.on, ZoneClick.dropsSavedOn(step, turningOn: turnOn), castModel.savedOn.map({ CastID.key($0) }) == member.key {
                castModel.savedOn = nil
            }
            switch step {
            case .on, .waiting:
                // While streaming is off every member starts a new attempt;
                // one already on while streaming may be mid-pairing.
                if !running || !member.facts.on || member.yielded {
                    switchZoneMember(member, on: true, attempts: &attempts, origin: origin)
                }
            case .off:
                if member.facts.on { switchZoneMember(member, on: false, attempts: &attempts) }
            case .castAnotherPlays, .castOneAtATime, .castBusy:
                DebugTrace.log("[AudioSync] zone \"\(zone.name)\": \(member.key) stays off (\(step))")
            case .absent, .needsAirPlay2, .inTarget:
                continue
            }
        }
        if let ids = origin.attemptsToBegin(attempts) { beginNativeAttempts(ids) }   // before the sender's speakers follow
        if origin == .remote { everyTimeGuard.turnedOnByPhone(attempts) }
        if turnOn && !engine.isRunning {
            startEngine(origin: origin)
        } else if engine.isRunning {
            applyAirPlaySelection()   // the sender's speakers follow the zone's switches
            syncLocalOutputs(origin: origin)
        }
        syncCast()
        stopIfIdle()
        retimeLocalOutputs()
        pushModel()
    }

    /// A notice for each speaker a phone's zone or preset left off because it
    /// asks for a code (S257): its prompt would wait on the Mac with nobody there.
    func postPairFirst(_ keys: [String]) {
        let listed = appModel.layout.thisMac + appModel.layout.connected
        for key in keys {
            guard let speaker = listed.first(where: { $0.key == key }) else { continue }
            DebugTrace.log("[AudioSync] web remote: \(key) stays off, it asks for a code")
            postNotice(text.remotePairFirst(speaker.name), subject: key, shortName: text.pairFirstNoticeName(speaker.name))
        }
    }

    /// Switches one member as its own switch would, without starting or
    /// stopping streaming; switched on, it is a new attempt.
    func switchZoneMember(_ member: ZoneMemberState, on: Bool, attempts: inout [String], origin: StartOrigin = .user) {
        switch member.kind {
        case .local:
            if on {
                clearNotices([member.key])
                enabledLocal.insert(member.appID)
            } else {
                enabledLocal.remove(member.appID)
            }
        case .airplay:
            if on {
                if refusedByHomeTheater(member.appID, origin: origin) || refusedAsCantPlay(member.appID, origin: origin) {
                    return
                }
                clearNotices([member.key])
                if origin.picksAgain, let receiver = NativeAirPlayID.receiver(member.appID) {
                    nativeAirPlay?.model.picked(receiver)
                }
                enabledAirPlay.insert(member.appID)
                attempts.append(member.appID)
            } else {
                endNativeAttempt(member.appID)   // a pairing under way stops
                enabledAirPlay.remove(member.appID)
                nativeSwitchedOff(member.appID)
            }
        case .cast:
            guard let device = CastID.device(member.appID) else { return }
            if on {
                if castModel.turnOn(device) == nil { clearNotices([Notice.cast(device)]) }
            } else {
                castModel.turnOff(device)
            }
        }
    }

    /// The zones as the windows show them: hidden members neither listed
    /// nor counted, so the rows and the count agree.
    func zoneSnapshot() -> [AppModel.Zone] {
        zones.map { zone in
            let members = zone.members.filter { !isHidden($0) }.compactMap(memberState)
            let allOn = clickPlan(members, keys: zone.members, streaming: true) == .turnOff
            var shown = AppModel.Zone(id: zone.id, name: zone.name, volume: zone.volume, allOn: allOn)
            let anyOn = members.contains { $0.facts.listed && $0.facts.on }
            for member in members {
                if member.facts.listed {
                    shown.present += 1
                    if member.facts.on { shown.on += 1 }
                    if member.facts.on && member.waiting { shown.waiting += 1 }
                }
                if member.facts.inTarget { shown.inPair += 1 }
                shown.members.append(zoneMember(member, zoneOn: anyOn))
            }
            return shown
        }
    }

    private func zoneMember(_ member: ZoneMemberState, zoneOn: Bool) -> AppModel.ZoneMember {
        let name = memberName(member)
        var note: String?
        var target: AppModel.ZoneTarget?
        if member.facts.needsAirPlay2 {
            note = text.needsAirPlay2
        } else if let receiver = member.target {
            let targetID = NativeAirPlayID.app(receiver)
            let targetName = shownName(airPlay: targetID)
            note = text.zoneMemberInTarget(targetName)
            target = AppModel.ZoneTarget(key: SpeakerKey.make(id: targetID, kind: .airplay), name: targetName)
        } else if !member.facts.listed {
            note = text.zoneMemberNotFound
        } else if member.kind == .cast, !member.facts.on, zoneOn, castModel.enabled != nil, castModel.away == nil {
            note = text.castStayedOff
        }
        return AppModel.ZoneMember(key: member.key, name: name, symbol: memberSymbol(member, name: name),
                                   speakerID: member.facts.listed ? member.appID : nil, note: note, target: target)
    }

    /// A member's name: the user's, else the one it is listed under, else
    /// the one its zone kept from an earlier listing (S286).
    func memberName(_ member: ZoneMemberState) -> String {
        let system = SpeakerZone.systemName(of: member.key, listed: listedName(member.key), in: zones)
        switch member.kind {
        case .airplay:
            return speakerNames.shown(key: SpeakerKey.make(id: member.appID, airplay: true),
                                      system: text.deviceName(system))
        case .cast:
            guard let device = CastID.device(member.appID) else { return text.deviceName(system) }
            return speakerNames.shown(key: CastID.key(device), system: text.deviceName(system))
        case .local: return shownName(local: member.appID, system: system)
        }
    }

    /// The name speaker `key` is listed under in this run, before the
    /// user's own; empty when there is none.
    private func listedName(_ key: String) -> String {
        guard let (id, kind) = SpeakerKey.parseAny(key) else { return "" }
        switch kind {
        case .airplay: return airplayNames[id] ?? ""
        case .cast: return castModel.zoneListedName(id, kept: SpeakerZone.storedName(of: key, in: zones))
        case .local: return localDevices[id]?.name ?? ""
        }
    }

    /// Keeps with its zone the name each member is listed under (S286), so a
    /// relaunch without it still shows that name.
    func rememberZoneNames() {
        var listed: [String: String] = [:]
        var icons: [String: String] = [:]
        for key in zones.flatMap(\.members) {
            let name = listedName(key)
            if !name.isEmpty { listed[key] = name }
            if let member = memberState(key), let icon = listedSymbol(member, name: name) { icons[key] = icon.rawValue }
        }
        let named = SpeakerZone.remembering(listed, icons: icons, in: zones)
        if named != zones { zones = named }
    }

    /// A member that isn't listed keeps the glyph its zone remembered, else a speaker's.
    private func memberSymbol(_ member: ZoneMemberState, name: String) -> DeviceIcon {
        listedSymbol(member, name: name)
            ?? zones.first { $0.members.contains(member.key) }?.memberIcons?[member.key].flatMap(DeviceIcon.init(rawValue:))
            ?? (member.kind == .airplay ? SpeakerTag.airplay.symbol(name: name) : .speaker)
    }

    /// The glyph of a member listed now; nil for a local device that isn't.
    private func listedSymbol(_ member: ZoneMemberState, name: String) -> DeviceIcon? {
        switch member.kind {
        // Out of view, a network member keeps the glyph its zone remembered (P244).
        case .airplay:
            guard member.facts.listed else { return nil }
            let receiver = NativeAirPlayID.receiver(member.appID)
            let product = receiver.flatMap { nativeAirPlay?.model.receivers[$0]?.product }
            return SpeakerTag.airplay.listedMemberSymbol(product: product, name: name)
        case .cast:
            guard member.facts.listed else { return nil }
            let product = CastID.device(member.appID).flatMap { castModel.devices[$0]?.product }
            return SpeakerTag.cast.listedMemberSymbol(product: product, name: name)
        case .local:
            // The rows pick a local badge by the device's own name, as `Speaker.symbol` does.
            guard let device = localDevices[member.appID] else { return nil }
            return SpeakerTag(transport: device.transport).symbol(name: device.name.isEmpty ? name : device.name)
        }
    }

    /// New Zone from Active Speakers: the speakers that are on, in the
    /// windows' order, leave their zones for the new one.
    func promptNewZone() {
        let outcome = NewZoneFromActive.run(onKeys: {
            let layout = appModel.layout
            return (layout.thisMac + layout.connected).filter(\.enabled).map(\.key)
        })
        switch outcome {
        case .needsSpeakers:
            menuBar?.close()
            showAlert(text.newZoneNeedsSpeakers, style: .informational)
        case let .create(members):
            nameInPlace(addZone(members: members))
        }
    }

    /// New Zone… in a speaker's Move to Zone menu: a zone of that speaker.
    func promptNewZone(with key: String, name: String) {
        nameInPlace(addZone(members: [key]))
    }

    private func addZone(members: [String]) -> String {
        let name = GroupName.forNewGroup(typed: "", existing: zones.map(\.name), numbered: text.numberedZone)
        let id = UUID().uuidString
        changeZones(ZoneEdit.adding(id: id, name: name, members: members, to: zones))
        pushModel()
        return id
    }

    /// The user edited who is in which zone: a speaker that left or joined
    /// one gets the own volume that keeps the level heard, here and in the
    /// presets (S518).
    func changeZones(_ edited: [SpeakerZone]) {
        var own: [String: Double] = [:]
        for (key, from, to) in SpeakerZone.moved(zones, edited) {
            own[key] = ownKept(key, from: from?.volume ?? SpeakerZone.noZoneVolume,
                               to: to?.volume ?? SpeakerZone.noZoneVolume)
        }
        presets = SpeakerPreset.following(zones, to: edited, in: presets)
        setZones(edited, own: own)
    }

    /// The own volume that keeps speaker `key` at the level heard as it goes
    /// from a zone at `from` to one at `to`; nil when it has that already, or
    /// its level isn't known.
    private func ownKept(_ key: String, from: Double, to: Double) -> Double? {
        guard let (id, kind) = SpeakerKey.parseAny(key) else { return nil }
        let own: Double
        let heard: Double
        switch kind {
        case .local:
            own = localVolume[id] ?? AppSettings.defaultVolume
            heard = asc_airplay_device_level(own, from)
        case .airplay:
            own = NativeAirPlayModel.ownVolume(id, stored: airplayVolume)
            heard = AirPlayDeviceLevel.level(own: own, zone: from, held: airplayHeldLevel[id])
        case .cast:
            return castModel.levelHeard(id, zone: from).map { SpeakerZone.own(key, heard: $0, joining: to) }
        }
        let kept = SpeakerZone.own(key, heard: heard, joining: to)
        return kept == own ? nil : kept
    }

    /// The new zone's name field opens empty in its header, its numbered name
    /// as the placeholder, which Return on nothing or Escape keeps.
    private func nameInPlace(_ id: String) {
        showMainWindow()
        guard let zone = appModel.zones.first(where: { $0.id == id }) else { return }
        appModel.startRename(zone, typing: "")
    }

    /// The name typed in zone `id`'s header; a blank name keeps the current one.
    func renameZone(_ id: String, to typed: String) {
        let renamed = ZoneEdit.renaming(id, to: typed, in: zones)
        guard renamed != zones else { return }
        zones = renamed   // saved by `zones`' didSet
        rereadCalibrateZoneSheet()
        pushModel()
    }

    /// Delete Zone: its members return to the plain lists; nothing else changes.
    func deleteZone(_ id: String) {
        guard zones.contains(where: { $0.id == id }) else { return }
        changeZones(zones.filter { $0.id != id })
        appModel.calibrateAll = CalibrateAllFlow.deletingZone(id, from: appModel.calibrateAll)
        pushModel()
    }

    func moveToZone(_ key: String, _ id: String) {
        changeZones(ZoneEdit.moving(key, to: id, in: zones))
        pushModel()
    }

    func removeFromZone(_ key: String) {
        changeZones(ZoneEdit.removing(key, from: zones))
        pushModel()
    }

    /// Only This Speaker in a member's ⋯ menu under its zone: each switch
    /// as the member's own would make it, streaming started or stopped once.
    func onlyThisSpeaker(_ key: String) {
        guard let zone = zones.first(where: { $0.members.contains(key) }) else { return }
        let members = zone.members.compactMap(memberState)
        let steps = ZoneLayout.onlyThis(key, members: members.map {
            ZoneLayout.Member(key: $0.key, listed: $0.facts.listed, on: $0.facts.on, cast: $0.kind == .cast,
                              busy: $0.facts.busy, yielded: $0.yielded)
        })
        guard !steps.isEmpty else {
            DebugTrace.log("[AudioSync] only \(key): nothing switches")
            return
        }
        DebugTrace.log("[AudioSync] only \(key) plays in zone \"\(zone.name)\"")
        var attempts: [String] = []
        for step in steps {
            guard let member = members.first(where: { $0.key == step.key }) else { continue }
            switchZoneMember(member, on: step.on, attempts: &attempts)
        }
        beginNativeAttempts(attempts)
        if steps.contains(where: \.on) && !engine.isRunning {
            startEngine(origin: .user)
        } else if engine.isRunning {
            applyAirPlaySelection()
            syncLocalOutputs(origin: .user)
        }
        syncCast()
        stopIfIdle()
        retimeLocalOutputs()
        pushModel()
    }

    /// Use <target> Instead (S247): the target takes the member's place,
    /// and the target's other members in the zone leave it.
    func useTargetInstead(in id: String, for key: String) {
        guard let receiver = memberState(key)?.target else { return }
        let target = SpeakerKey.make(id: NativeAirPlayID.app(receiver), kind: .airplay)
        let members = (nativeAirPlay?.model.members(of: receiver) ?? [])
            .map { SpeakerKey.make(id: NativeAirPlayID.app($0), kind: .airplay) }
        changeZones(ZoneEdit.usingTarget(target, for: Set(members + [key]), in: id, zones: zones))
        pushModel()
    }

    // MARK: - Auto-connect, login item

    /// Speakers marked auto-connect that just appeared (or were there at launch):
    /// switch them on, then start streaming once for all of them. Speakers still
    /// on from the last session only need the stream started.
    func autoConnect(_ keys: [String]) {
        guard !LaunchAutoConnect.skipped else { return }
        let hits = hiddenSpeakers.autoConnecting(keys, marked: autoConnect)
        guard !hits.isEmpty else { return }
        DebugTrace.log("[AudioSync] auto-connect \(hits)")
        for key in hits where !isEnabled(key) {
            guard let (id, airplay) = SpeakerKey.parse(key) else { continue }
            if airplay, refusedByHomeTheater(id, origin: .automatic) { continue }
            // Switched on automatically: an AirPlay speaker's code request becomes a notice.
            if airplay { enabledAirPlay.insert(id) } else { enabledLocal.insert(id) }
        }
        let hasSpeaker = StreamingPolicy.hasSpeaker(enabledAirPlay: playableAirPlay.union(castSwitchedOn),
                                                    enabledLocal: enabledLocal)
        if StreamingPolicy.autoConnectStarts(hasSpeaker: hasSpeaker, streaming: engine.isRunning,
                                             userStopped: userStopped, autoStartFailed: autoStartFailed) {
            startEngine(origin: .automatic)
        } else if engine.isRunning {
            applyAirPlaySelection()   // the speakers just switched on join the session under way
            syncLocalOutputs(origin: .automatic)
        }
        pushModel()
    }

    private func isEnabled(_ key: String) -> Bool {
        guard let (id, airplay) = SpeakerKey.parse(key) else { return false }
        return airplay ? enabledAirPlay.contains(id) : enabledLocal.contains(id)
    }

    func setLaunchAtLogin(_ on: Bool) {
        let service = SMAppService.mainApp
        externalReads.loginChanged()
        clearNotices([Notice.login])   // a new attempt
        if on, AppLifecycle.runsFromTemporaryPlace(Bundle.main.bundlePath) {
            // The login item would point at a copy that goes away (S436).
            notify(text.launchAtLoginMoveToApplications, origin: .user, subject: Notice.login,
                   shortName: text.launchAtLoginNoticeName(turningOn: true))
            launchAtLogin = service.status == .enabled
            pushModel()
            return
        }
        do {
            if on { try service.register() } else { try service.unregister() }
        } catch {
            DebugTrace.log("[AudioSync] login item: \(error)")
            notify(Notice.loginRefused(turningOn: on, text), origin: .user, subject: Notice.login,
                   shortName: text.launchAtLoginNoticeName(turningOn: on))
        }
        if on && service.status == .requiresApproval {
            notify(text.launchAtLoginNeedsApproval, origin: .user, subject: Notice.login, style: .informational,
                   shortName: text.loginItemOffNoticeName)
            SMAppService.openSystemSettingsLoginItems()
        }
        launchAtLogin = service.status == .enabled
        pushModel()
    }
}
