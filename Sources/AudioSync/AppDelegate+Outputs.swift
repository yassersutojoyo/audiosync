import AppKit

// Speaker and source state, the local output list and output sync.

/// The running engine, as the local-output sync drives it.
extension StreamEngine: LocalOutputEngine {}

extension AppDelegate {

    // MARK: - Speaker / source state (shared by the window and the menu bar panel)

    private func effectiveGain(_ uid: String) -> Double {
        LocalOutputGain.gain(uid, solo: calibrationRun?.soloUID ?? calibrateAllRun?.localSolo, volumes: localVolume,
                             zones: zones, master: systemMaster.position(for: uid))
    }

    /// Zone `id`'s volume (0 to 100, S245); its playing members hear it at once (S249).
    func setZoneVolume(_ id: String, _ position: Double) {
        guard let v = VolumeCurve.accepted(position), let index = zones.firstIndex(where: { $0.id == id }) else { return }
        zones[index].volume = v
        pushModel()
    }

    /// Every zone volume to the speakers, as a master change does (S72,
    /// S249): local gains, the AirPlay sender's zones by receiver ID, and
    /// the Cast device in a session.
    func applyZoneVolumes() {
        reapplyLocalGains()
        nativeAirPlay?.setZones(nativeZoneVolumes(zones))
        if let level = castModel.setZones(SpeakerZone.volumes(zones, kind: .cast)) { sendCastVolume(level) }
    }

    /// The zones and the own volumes in `own`, by speaker key, in one step:
    /// a speaker that plays gets one level, the final one (S252, S518).
    func setZones(_ edited: [SpeakerZone], own: [String: Double]) {
        var native: [String: Double] = [:]
        var cast: [String: Double] = [:]
        for (key, volume) in own {
            guard let (id, kind) = SpeakerKey.parseAny(key) else { continue }
            switch kind {
            case .local:
                localVolume[id] = volume
            case .airplay:
                airplayVolume[id] = volume
                airplayHeldLevel[id] = nil
                if let receiver = NativeAirPlayID.receiver(id) { native[receiver] = volume }
            case .cast:
                cast[id] = volume
            }
        }
        // Ahead of `zones`' didSet, which sends zone moves alone and then finds none.
        nativeAirPlay?.setZones(nativeZoneVolumes(edited), own: native)
        if let level = castModel.setZones(SpeakerZone.volumes(edited, kind: .cast), own: cast) { sendCastVolume(level) }
        zones = edited
        reapplyLocalGains()
    }

    /// The volume in `zones` of every AirPlay speaker in one, by receiver ID.
    func nativeZoneVolumes(_ zones: [SpeakerZone]) -> [String: Double] {
        var out: [String: Double] = [:]
        for (appID, volume) in SpeakerZone.volumes(zones, kind: .airplay) {
            if let receiver = NativeAirPlayID.receiver(appID) { out[receiver] = volume }
        }
        return out
    }

    /// Every running local output gets its gain again.
    func reapplyLocalGains() {
        LocalOutputSync.reapplyGains(on: engine, gain: { effectiveGain($0) })
    }

    func logLocalGains() {
        let limiterDb = engine.takeLimiterDb()
        for uid in engine.activeOutputUIDs { engine.logGain(uid: uid, g: effectiveGain(uid), limiterDb: limiterDb) }
    }

    func setLocalEnabled(_ uid: String, _ on: Bool, origin: StartOrigin = .user) {
        if on { clearNotices([SpeakerKey.make(id: uid, airplay: false)]) }   // a new attempt
        if on { enabledLocal.insert(uid) } else { enabledLocal.remove(uid) }
        if StreamingPolicy.startsStreaming(turnedOn: on, streaming: engine.isRunning) {
            startEngine(origin: origin)   // picking a speaker starts streaming to it
        } else {
            syncLocalOutputs(origin: origin)
            stopIfIdle()
        }
        pushModel()
    }

    /// With every speaker switched off there is nothing to stream to, unless
    /// the session started that way and waits for its first speaker.
    func stopIfIdle() {
        noteSessionSpeaker()
        if StreamingPolicy.isIdle(streaming: streamingShown,
                                  hadSpeaker: CaptureOpen.hadSpeaker(starting: engine.isStarting, startHad: startHadSpeaker,
                                                                     sessionHad: sessionHadSpeaker),
                                  enabledAirPlay: playableAirPlay.union(castSwitchedOn), enabledLocal: enabledLocal) {
            stopEngine(.noSpeakerOn)
        }
    }

    /// A session that started with every speaker off has one now that one
    /// plays: a local output that started, an AirPlay speaker the sender
    /// plays to, or the Cast speaker in Playing.
    func noteSessionSpeaker() {
        guard engine.isRunning, !sessionHadSpeaker else { return }
        let switchedOn = StreamingPolicy.hasSpeaker(enabledAirPlay: playableAirPlay.union(castSwitchedOn),
                                                    enabledLocal: enabledLocal)
        if StreamingPolicy.countsForSession(switchedOn: switchedOn, playing: !calibratePlayingIDs().isEmpty) {
            sessionHadSpeaker = true
        }
    }

    /// Whether a speaker that is on can be heard, or is about to be: not one its device refuses or another app holds,
    /// one off the list, or a network speaker that waits or reconnects (S162).
    var speakerCanBeHeard: Bool {
        let now = ProcessInfo.processInfo.systemUptime
        let local = enabledLocal.subtracting(stallRetry.held(nowS: now)).subtracting(refusalRetry.held(nowS: now))
        let airPlay = playableAirPlay.compactMap(NativeAirPlayID.receiver)
        return !local.isDisjoint(with: localListed) || castModel.canBeHeard
            || airPlay.contains { nativeAirPlay?.model.canBeHeard($0) == true }
    }

    /// The Mac's own output follows the speakers that are on (`OwnOutput`),
    /// and is looked at again when it is due to change.
    func followOwnOutput() {
        guard engine.isRunning else { return }
        // A local speaker is attached before its device starts, which that device may refuse.
        let playing = calibratePlayingIDs().subtracting(engine.activeOutputUIDs).union(engine.startedOutputUIDs)
        var heardAfterS: Double? = playing.isEmpty ? nil : 0
        // An AirPlay speaker is heard only L after it starts playing.
        if !playing.isEmpty, playing == calibratePlayingAirPlay() { heardAfterS = (networkWaitMs ?? 0) / 1000 }
        let now = ProcessInfo.processInfo.systemUptime, dueBefore = ownOutput.dueAt
        ownOutput.update(present: speakerCanBeHeard, heardAfterS: heardAfterS, now: now)
        engine.silencesSource = ownOutput.silent
        systemMaster.joins(speakerCanBeHeard)
        if !ownOutput.silent { systemMaster.silences(false) }
        guard let due = ownOutput.dueAt, due != dueBefore else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + (due - now) + 0.01) { [weak self] in self?.followOwnOutput() }
    }

    func setLocalVolume(_ uid: String, _ position: Double) {
        guard let v = VolumeCurve.accepted(position) else { return }
        localVolume[uid] = v
        engine.setGain(uid: uid, g: effectiveGain(uid))
        pushModel()
    }

    /// Per drag, not per step: a slider sends many positions while it moves.
    func logLocalVolume(_ uid: String) {
        guard let v = localVolume[uid] else { return }
        DebugTrace.log("[AudioSync] volume of \(uid) set to \(String(format: "%.2f", v))")
        engine.logGain(uid: uid, g: effectiveGain(uid), limiterDb: engine.takeLimiterDb())
    }

    /// The master is the default output's own volume, which the other speakers
    /// follow (S493, S500). Where that output has none it is a gain on what
    /// AudioSync plays: a local speaker's gain and the AirPlay and Cast
    /// streams' samples, never a speaker's own or device volume (S413, S415).
    func setMasterVolume(_ position: Double, by source: MasterSource) {
        guard let v = VolumeCurve.accepted(position) else { return }
        let before = systemMaster.shown
        if !systemMaster.set(v, by: source) {
            masterVolume = MasterMute.snapped(v)
            systemMaster.inAppMoved()
            applyMaster()
        }
        masterTrail.moved(from: before, to: systemMaster.silence == .muted ? 0 : systemMaster.shown, by: source)
        if DebugTrace.enabled {
            // Per drag, not per step: logged once the master rests.
            NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(logMasterGains), object: nil)
            perform(#selector(logMasterGains), with: nil, afterDelay: 0.5)
        }
    }

    /// The master's gain to every speaker that plays, and the master to the views.
    private func applyMaster() {
        reapplyLocalGains()
        nativeAirPlay?.setMaster(systemMaster.position(for: nil))
        castSender?.setMaster(systemMaster.position(for: nil))
        pushModel()
    }

    /// AudioSync's own master in the settings follows where the other speakers are heard, so an older
    /// version plays them no louder (S516).
    func saveMasterForOlderVersions() {
        let master = systemMaster.forOlderVersions
        guard master != savedMaster else { return }
        savedMaster = master
        store.save(number: master, with: systemMaster)
    }

    func makeSystemMaster() -> SystemMaster {
        var host = SystemMaster.Host()
        host.row = { [weak self] uid in self?.heardRow(uid) }
        host.setRow = { [weak self] uid, row in self?.localVolume[uid] = row }
        host.foldPresets = { [weak self] uid, fold, moved in
            guard let self else { return }
            let key = SpeakerKey.make(id: uid, airplay: false)
            self.presets = self.presetFolds.folded(self.presets, key, own: self.localVolume[uid], fold, moved)
        }
        host.foldPresetsWhole = { [weak self] in self?.giveUpOldMaster() }
        host.inAppMaster = { [weak self] in self?.masterVolume ?? AppSettings.defaultMaster }
        host.setInAppMaster = { [weak self] in self?.masterVolume = $0 }
        host.setInAppUnmute = { [weak self] in self?.appModel.startMuted(from: $0) }
        host.savedMaster = { [weak self] in self.map { $0.savedMaster ?? $0.masterVolume } ?? AppSettings.defaultMaster }
        host.saveFirst = { [store] in
            store.save(masterMemory: $0)
            return store.synced()
        }
        host.keepFold = { [weak self] changes in
            guard let self else { return }
            self.store.keepFold(of: self.systemMaster, rows: { self.localVolume }, presets: { self.presets }, changes)
        }
        host.save = { [weak self] memory in
            guard let self else { return }
            self.store.together {   // a record counts only with the number it was saved with
                self.store.save(masterMemory: memory)
                self.saveMasterForOlderVersions()
            }
        }
        host.changed = { [weak self] in
            guard let self else { return }
            if self.systemMaster.silence != .muted { self.clearNotices([Notice.masterMuted]) }
            if self.systemMaster.silence != .atZero { self.clearNotices([Notice.masterAtZero]) }
            self.saveMasterForOlderVersions()
            self.applyMaster()
        }
        host.notice = { [weak self] in self?.postMasterNotice($0) }
        return SystemMaster(memory: masterMemoryAtLaunch, access: CoreAudioDeviceVolumeAccess(), host: host)
    }

    private func postMasterNotice(_ notice: MasterNotice) {
        let subject: String
        switch notice {
        case .lower: subject = Notice.masterLower
        case .muted: subject = Notice.masterMuted
        case .atZero: subject = Notice.masterAtZero
        }
        postNotice(text.masterIsSystemVolume(notice), subject: subject,
                   shortName: text.masterIsSystemVolumeNoticeName, info: true)
    }

    /// The row output `uid` was ever heard through AudioSync at; nil for one that never was (S502).
    private func heardRow(_ uid: String) -> Double? {
        let heard = localVolumeMemory.remembered[uid] != nil || localOnAtLaunch.contains(uid)
        return localVolume[uid] ?? (heard ? AppSettings.defaultVolume : nil)
    }

    /// The default output changed. One the list doesn't have yet waits for the
    /// list's own pass, which knows a moved output from a new one.
    func defaultOutputChanged() {
        let next = defaultOutput()
        if let next, !localOrder.contains(next.uid) { devicesChanged() } else { systemMaster.follow(next) }
    }

    /// macOS's default output, whose volume is the master where it has one.
    func defaultOutput() -> SystemMaster.Output? {
        guard let device = devices.defaultOutputDevice(), !device.uid.isEmpty else { return nil }
        return SystemMaster.Output(uid: device.uid, device: device.id, name: device.name,
                                   source: AudioDevices.outputDataSource(of: device.id))
    }

    /// The speakers in `ids` are about to play: each new one gets its first row (S503).
    func giveFirstRows(_ ids: some Sequence<String>, airplay: Bool) {
        for id in ids {
            let hasRow = (airplay ? airplayVolume[id] : localVolume[id]) != nil
            guard metSpeakers.switchedOn(SpeakerKey.make(id: id, airplay: airplay), hasRow: hasRow),
                  let row = systemMaster.firstRow(of: airplay ? nil : id) else { continue }
            if airplay { airplayVolume[id] = row } else { localVolume[id] = row }
            DebugTrace.log("[AudioSync] \(id) plays for the first time: its row starts at \(String(format: "%.1f", row))")
        }
    }

    @objc private func logMasterGains() {
        if let line = masterTrail.settled() { DebugTrace.log("[AudioSync] \(line)") }
        logLocalGains()
    }

    // MARK: - Local delays (the local delay model, LocalDelay.swift, S172 to S181)

    /// The user's offset for local speaker `uid`, relative to the reference
    /// (S175); it applies at once, and the others follow when it was the
    /// lowest (S177).
    func setLocalOffset(_ uid: String, _ rawMs: Double) {
        guard let ms = LocalDelay.sanitizedOffset(rawMs) else { return }   // not finite: ignored
        let differs = CalibrationStatus.offsetDiffers(stored: localOffsetMs[uid], clamped: ms)
        localOffsetMs[uid] = ms
        if differs {
            calibrationOffsetChanged(uid)
            retimeLocalOutputs()
        }
        pushModel()
    }

    /// The user's AirPlay delay, as the field shows it (S178, S181), against
    /// `senderMs` when given, else the sender's latency now.
    func setAirPlayDelay(_ rawMs: Double, senderMs: Double? = nil) {
        var next = airPlayDelay
        guard next.enter(rawMs, senderMs: senderMs ?? nativeSenderLatencyMs) else { return }
        airPlayDelay = next
        retimeLocalOutputs()
        pushModel()
    }

    /// The user's extra AirPlay delay A, as the field shows it (S178, S181).
    func setAirPlayExtra(_ rawMs: Double) {
        guard let adjustment = LocalDelay.sanitizedAdjustment(rawMs) else { return }
        airPlayDelay.adjustmentMs = adjustment
        retimeLocalOutputs()
        pushModel()
    }

    /// The native sender's latency L_s (its configured default until it
    /// reports one) plus E, the largest latency the AirPlay speakers in the
    /// stream reported (S283).
    var nativeSenderLatencyMs: Double {
        let estimate = nativeAirPlay?.model.receiverLatency.estimateMs ?? 0
        guard let reported = nativeAirPlay?.model.latencyMs, reported > 0 else {
            return LocalDelay.senderDefaultLatencyMs + estimate
        }
        return reported + estimate
    }

    /// L, what the AirPlay delay field shows and local speakers wait for
    /// while an AirPlay speaker is chosen (S178).
    var airPlayLatencyMs: Double { airPlayDelay.latencyMs(senderMs: nativeSenderLatencyMs) }

    /// An AirPlay speaker is chosen and the sender lists it as able to play,
    /// or playing (`NativeAirPlayModel.soundingIDs`, `NativeSyncRule`, S79).
    /// A chosen speaker that is unplugged today has nothing for local
    /// speakers to wait for.
    var airPlayChosenAndListed: Bool {
        let listed = nativeAirPlay?.model.soundingIDs ?? []
        return NativeSyncRule().airPlayChosen(enabled: enabledAirPlay, listed: listed)
    }

    /// The hold-back of every local speaker taking part: switched on and
    /// listed now, or lost a moment ago (S172, S176, S328). They wait for L
    /// while an AirPlay speaker is chosen, for the Cast speaker's offset while
    /// one is, and for the longer of the two when both are, whatever the
    /// source (S244).
    func localHoldBackTargets() -> [String: Double] {
        let takingPart = localListed.filter(enabledLocal.contains) + briefLoss.held.filter(enabledLocal.contains).sorted()
        return networkHoldBacks.localHoldBacks(takingPart: takingPart, reference: localReference, offsets: localOffsetMs)
    }

    var networkHoldBacks: NetworkHoldBack.Targets {
        NetworkHoldBack.Targets(airPlayChosen: airPlayChosenAndListed, latencyMs: airPlayLatencyMs, cast: castModel)
    }

    /// What the network speakers play at: L while an AirPlay speaker is
    /// chosen, the Cast speaker's offset while one is on, the longer of both.
    var networkWaitMs: Double? { networkHoldBacks.waitMs }

    /// Holds the AirPlay speakers or the Cast feed back, live, so both play
    /// at the longer of L and the Cast offset (C77), and says so in a notice
    /// when the AirPlay sender's delay limit leaves its speakers ahead.
    func syncNetworkHoldBacks() {
        let targets = networkHoldBacks
        let wanted = targets.airPlayMs
        if let native = nativeAirPlay, native.setHoldBack(wanted) {
            DebugTrace.log("[AudioSync] AirPlay speakers held back \(Int(NetworkHoldBack.airPlayAppliedMs(wanted).rounded())) ms "
                + "for the Google Cast speaker (asked \(Int(wanted.rounded())) ms)")
        }
        let castWait = targets.castMs
        if let sender = castSender, sender.setHoldBack(castWait) {
            DebugTrace.log("[AudioSync] Cast: the feed is held back \(Int(castWait.rounded())) ms to meet L")
        }
        let device = targets.cast == nil ? nil : castModel.enabled
        let aheadMs = NetworkHoldBack.airPlayAheadMs(wanted, offsetsMs: nativeAirPlay?.speakerOffsetsMs ?? [])
        guard let step = airPlayAheadNotice.update(device: device, aheadMs: aheadMs) else { return }
        if let cleared = step.clear { clearNotices([Notice.airPlayAhead(cleared)]) }
        if let shown = step.post {
            postNotice(text.airPlayAheadOfCast(tenths: shown.tenths, speaker: castName(shown.device)),
                       subject: Notice.airPlayAhead(shown.device),
                       shortName: text.airPlayAheadNoticeName(castName(shown.device)))
        }
    }

    /// Gives every running local speaker whose hold-back changed its new one
    /// (S177): called whenever the speakers taking part, an offset, the
    /// reference, whether an AirPlay speaker is chosen, or L may have changed.
    /// One whose hold-back is the same gets no call, so it doesn't resync.
    func retimeLocalOutputs() {
        syncNetworkHoldBacks()   // the same changes move how long AirPlay and Cast wait for each other
        guard engine.isRunning else {
            localHoldBacks = [:]
            return
        }
        let running = Set(engine.activeOutputUIDs)
        localHoldBacks = localHoldBacks.filter { running.contains($0.key) }
        let targets = localHoldBackTargets()
        syncHeldLeads(targets: targets)
        let calls = LocalDelay.retimes(applied: localHoldBacks, holdBacks: targets)
        guard !calls.isEmpty else { return }
        for (uid, holdBack) in calls.sorted(by: { $0.key < $1.key }) {
            localHoldBacks[uid] = holdBack
            if let frames = engine.delayFrames(uid: uid),
               !LocalDelay.retimeMoves(toMs: holdBack, captureRate: engine.captureRate, delayFrames: frames) { continue }
            engine.setDelay(uid: uid, ms: holdBack)
        }
        DebugTrace.log("[AudioSync] local delays re-timed: "
            + calls.sorted(by: { $0.key < $1.key }).map { "\($0.key) \(Int($0.value.rounded())) ms" }
                .joined(separator: ", "))
    }

    /// Lets go of the held start leads (S328) that no longer count
    /// (`LocalBriefLoss.keepsLead`); the rest count at their current
    /// hold-backs.
    private func syncHeldLeads(targets: [String: Double]) {
        let now = ProcessInfo.processInfo.systemUptime
        for (uid, since) in engine.heldLeadTimes {
            if briefLoss.keepsLead(of: uid, lostAt: since, now: now, listed: localListed.contains(uid),
                                   enabled: enabledLocal.contains(uid), isReference: uid == localReference,
                                   publishedAgain: engine.publishedLead(uid: uid)) {
                if let ms = targets[uid] { engine.setHeldLeadDelay(uid: uid, ms: ms) }
            } else {
                engine.releaseHeldLead(uid: uid)
            }
        }
    }

    /// Ends the brief losses and held start leads that are due (S328), and
    /// checks again when the next one is.
    func checkBriefLosses() {
        let now = ProcessInfo.processInfo.systemUptime
        if briefLoss.expire(now: now) {
            DebugTrace.log("[AudioSync] a lost speaker's 10 s are up: it no longer counts for the others' delays")
        }
        retimeLocalOutputs()
        guard let due = briefLoss.nextCheck(now: now, held: engine.heldLeadTimes,
                                            playing: engine.activeOutputUIDs) else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + max(0, due - now) + 0.05) { [weak self] in
            self?.checkBriefLosses()
        }
    }

    /// A device list came in: the reference and the speakers taking part
    /// follow it (S173, S172), and a speaker that left the list counts for
    /// 10 s more (S328).
    func noteLocalDeviceList(_ devices: [AudioDevices.Device]) {
        localListed = devices.map(\.uid).filter { !$0.isEmpty }
        freshLinks.noteListing(localListed, now: ProcessInfo.processInfo.systemUptime,
                               session: engine.isRunning ? session : nil)
        localReference = LocalDelay.reference(in: devices, offsetsAtStart: localOffsetsAtStart)
        let heldBefore = briefLoss.held
        briefLoss.noteListing(localListed, enabled: enabledLocal, reference: localReference,
                              now: ProcessInfo.processInfo.systemUptime)
        if briefLoss.held != heldBefore {   // a speaker lost, or back and soon playing again
            DispatchQueue.main.async { [weak self] in self?.checkBriefLosses() }
        }
        dataSourceWatch.onChange = { [weak self] in
            self?.defaultOutputChanged()
            self?.pushModel()
        }
        dataSourceWatch.follow(devices)
        nameWatch.onChange = { [weak self] in self?.devicesChanged() }
        nameWatch.follow(devices)
    }

    /// Whole-system source: follow whichever player is playing. App source: that
    /// app, if it is scriptable. Input device: nothing to control.
    func updateNowPlayingTarget() {
        nowPlaying.players = NowPlayingMonitor.players(for: audioSource)
        nowPlaying.source = audioSource
        if nowPlaying.noteSource(audioSource) {
            DispatchQueue.main.async { [weak self] in self?.sendTrackInfo() }
        }
        nowPlaying.refresh()
    }

    func setSource(_ source: AudioSource, origin: StartOrigin) {
        let change = SourceSwitch.decide(from: audioSource, to: source, streaming: streamingShown)
        clearNotices(SourceSwitch.noticesCleared(by: change, streaming: engine.isRunning,
                                                  inputWaiting: engine.waitsForInput))
        guard change != .none else {
            microphoneRequest.repicked(source: source, pair: currentInputPair)
            return
        }
        clearNotices(Notice.startDone(in: appModel.notices, text))
        microphoneRequest.supersedeSwitch()   // a switch still waiting on the prompt is out of date
        let old = audioSource
        lastMix = LastMix.kept(lastMix, leaving: old, for: source)
        audioSource = source
        updateNowPlayingTarget()
        // The tap is built for one source; switching rebuilds only it, under
        // the speakers (S141).
        autoStartFailed = false
        if change == .restart { startEngine(origin: origin, switching: .source(from: old, to: source)) }
        pushModel()
    }

    /// The channel pair stored for the input source (`InputChannelPair.index`);
    /// 0 for every other source.
    var currentInputPair: Int {
        guard case .input(let uid) = audioSource else { return 0 }
        return inputPairs[uid] ?? 0
    }

    /// Chooses the channel pair the input source plays (S14). A running
    /// session rebuilds its capture on it, as for a source switch.
    func setInputPair(_ index: Int) {
        guard case .input(let uid) = audioSource else { return }
        let channels = devices.allInputDevices().first { $0.uid == uid }?.inputChannels ?? 0
        let change = InputChannelPair.change(from: currentInputPair, to: index, channels: channels,
                                             streaming: engine.isRunning, inputAway: engine.inputAway)
        clearNotices(SourceSwitch.noticesCleared(by: change, streaming: engine.isRunning,
                                                  inputWaiting: engine.waitsForInput))
        guard change != .none else {
            if InputChannelPair.stores(index, over: currentInputPair) {
                inputPairs[uid] = index == 0 ? nil : index
                engine.followInputPair(currentInputPair)
                pushModel()
            }
            microphoneRequest.repicked(source: audioSource, pair: index)
            return
        }
        microphoneRequest.supersedeSwitch()   // a switch still waiting on the prompt is out of date
        let old = currentInputPair
        inputPairs[uid] = index == 0 ? nil : index
        autoStartFailed = false
        if change == .restart { startEngine(origin: .user, switching: .inputPair(uid: uid, from: old, to: index)) }
        pushModel()
    }

    // MARK: - List reconciliation (local outputs)

    /// `keepListed`: a virtual device listed once this session stays there, so
    /// switching it off doesn't make it vanish under the pointer (S151).
    func reconcileLocal(keepListed: Bool = true) {
        let outputs = devices.allOutputDevices().filter {
            !$0.uid.isEmpty && $0.name != SourceCapture.aggregateName   // hide our private aggregate
        }
        migrateLocalDelays(listed: outputs)   // once, before auto-connect below (S179)
        if let uid = store.speakerOnAtInstall(listed: outputs, firstInstall: freshInstall) { enabledLocal.insert(uid) }
        // Virtual devices are hidden unless asked for, or the user chose them.
        let chosen = SpeakerKey.chosenOutputs(on: enabledLocal, autoConnect: autoConnect, zones: zones, presets: presets)
        if !keepListed { listedThisSession.forget() }
        let available = listedThisSession.list(outputs, showVirtual: showVirtualDevices, keep: chosen)
        followMovedOutputs(available.filter { !localOrder.contains($0.uid) }, listed: Set(outputs.map(\.uid)))
        seedBluetoothOffsets(listed: outputs)   // after the moves, so a moved output keeps its offset
        systemMaster.follow(defaultOutput())   // after both, since it stores a row for an output new to it
        systemMaster.listed(outputs.map { ($0.uid, $0.id) })
        var known = Set(localOrder)
        var appeared: [String] = []
        for device in available {
            localDevices[device.uid] = device
            if known.insert(device.uid).inserted { appeared.append(device.uid) }
        }
        localOrder = available.map(\.uid)
        syncLocalOutputs(available: available, origin: .automatic)
        autoConnect(appeared.map { SpeakerKey.make(id: $0, airplay: false) })
        pushModel()
    }

    /// A Bluetooth output listed for the first time and never set starts at
    /// its reported latency over the reference's, plus 80 ms when the
    /// reference isn't Bluetooth (S455). Outputs in the first list a build
    /// with the seed sees count as seen, except on a first install, and so
    /// does every output with a volume, switch, auto-connect or name stored.
    private func seedBluetoothOffsets(listed outputs: [AudioDevices.Device]) {
        guard !outputs.isEmpty else { return }   // Core Audio not answering yet
        let stored = store.seenLocalOutputs
        let keyed = autoConnect.union(speakerNames.custom.keys).compactMap { key -> String? in
            guard let (id, airplay) = SpeakerKey.parse(key), !airplay else { return nil }
            return id
        }
        var seen = (stored ?? (freshInstall ? [] : Set(outputs.map(\.uid))))
            .union(localVolume.keys).union(enabledLocal).union(keyed)
        let referenceUID = LocalDelay.reference(in: outputs, offsetsAtStart: localOffsetsAtStart)
        let reference = outputs.first { $0.uid == referenceUID }
        for device in outputs where !seen.contains(device.uid) {
            let bluetooth = BluetoothIOBuffer.isBluetooth(transport: device.transport)
            if bluetooth, device.uid != referenceUID, localOffsetMs[device.uid] == nil {
                // An unread latency leaves the output unseen, for the next list to try again.
                guard let reference, let referenceMs = OutputRenderer.reportedLatencyMs(device: reference.id),
                      let latencyMs = OutputRenderer.reportedLatencyMs(device: device.id) else { continue }
                if let seed = LocalDelay.bluetoothSeed(
                    bluetooth: true, isReference: false, known: false, hasOffset: false,
                    latencyMs: latencyMs, referenceLatencyMs: referenceMs,
                    referenceBluetooth: BluetoothIOBuffer.isBluetooth(transport: reference.transport)) {
                    DebugTrace.log("[AudioSync] Bluetooth output \(device.uid) listed for the first time: offset "
                        + "starts at \(Int(seed.rounded())) ms (reports \(Int(latencyMs.rounded())) ms, "
                        + "the reference \(Int(referenceMs.rounded())) ms)")
                    setLocalOffset(device.uid, seed)
                }
            }
            seen.insert(device.uid)
        }
        if seen != stored { store.save(ids: seen, forKey: AppSettings.Keys.seenLocalOutputs) }
    }

    /// What was set for an output that left goes to the one of its name that
    /// appeared under a new UID (`SpeakerIDMigration.movedOutputs`, S384).
    private func followMovedOutputs(_ appeared: [AudioDevices.Device], listed: Set<String>) {
        var saved = SpeakerIDMigration.Saved(enabledAirPlay: enabledAirPlay, airplayVolumes: airplayVolume,
                                             groups: groups, autoConnect: autoConnect, zones: zones,
                                             presets: presets, names: speakerNames, hidden: hiddenSpeakers,
                                             enabledLocal: enabledLocal, localVolumes: localVolume,
                                             localOffsets: localOffsetMs)
        let moves = SpeakerIDMigration.movedOutputs(appeared: appeared, seen: localDevices, listed: listed,
                                                    saved: saved, met: metSpeakers.keys ?? [])
        guard !moves.isEmpty else { return }
        for (new, old) in moves {
            saved = SpeakerIDMigration.localMoved(old, as: new, in: saved)
            let current = appeared.first { $0.uid == new }.flatMap { deviceVolumes.level($0.id) }
            localVolumeMemory.moved(old, to: new, current: current)
            systemMaster.moved(old, to: new)
            metSpeakers.moved(SpeakerKey.make(id: old, airplay: false), to: SpeakerKey.make(id: new, airplay: false))
            localDevices[old] = nil   // its UID counts as new if the device comes back to that port
        }
        groups = saved.groups
        zones = saved.zones
        presets = saved.presets
        autoConnect = saved.autoConnect
        speakerNames = saved.names
        hiddenSpeakers = saved.hidden
        enabledLocal = saved.enabledLocal
        localVolume = saved.localVolumes
        localOffsetMs = saved.localOffsets
        saveLocalVolumes()
        clearNotices(moves.values.map { SpeakerKey.make(id: $0, airplay: false) })
    }

    // MARK: - Local renderers (the running engine follows the speakers that are on)

    /// The local outputs switched on that no retry holds back: those a sync attaches.
    func attachableLocal(nowS: Double) -> Set<String> {
        enabledLocal.subtracting(freshLinks.held).subtracting(stallRetry.held(nowS: nowS))
            .subtracting(refusalRetry.held(nowS: nowS))
    }

    /// Starts a renderer for every local speaker that is on and present, and
    /// stops the renderers of speakers switched off (`LocalOutputSync.plan`).
    /// `provided` is a device list the caller has just read; without one the
    /// devices are read here. A speaker whose renderer won't start is switched
    /// off and gets a notice, plus an alert when `origin` is the user, unless
    /// its listed device only refused the start: that one stays on (S331).
    /// `formatReopens` start again because their device's format changed
    /// (S330), never as a stall's reopen, even inside its trial.
    func syncLocalOutputs(available provided: [AudioDevices.Device]? = nil, origin: StartOrigin = .user,
                          formatReopens: Set<String> = []) {
        let listing = provided ?? devices.allOutputDevices()
        noteLocalDeviceList(listing)   // the reference follows the list, streaming or not
        OutputFormatWatch.startReopens.settle(enabled: enabledLocal, listed: Set(listing.map(\.uid)))
        guard engine.isRunning else { return }   // stopped: startEngine syncs them once it runs

        let now = ProcessInfo.processInfo.systemUptime
        let listed = Set(listing.map(\.uid))
        clearNotices(stallRetry.settle(enabled: enabledLocal, listed: listed, nowS: now)
            .map { SpeakerKey.make(id: $0, airplay: false) })
        let unlistedBusy = refusalRetry.settle(enabled: enabledLocal, listed: listed)
        unlistedBusy.forEach { goneNotices.busyLeft($0) }
        clearNotices(unlistedBusy.map { SpeakerKey.make(id: $0, airplay: false) })
        clearNotices(runawayRetry.settle(enabled: enabledLocal, listed: listed)
            .map { SpeakerKey.make(id: $0, airplay: false) })
        let gone = goneNotices.settle(enabled: enabledLocal, listed: listed)   // after the stall settle, which would clear it
        clearNotices(gone.clear.map { SpeakerKey.make(id: $0, airplay: false) })
        for uid in gone.post {
            postNotice(text.outputLost(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerLostNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
        }
        followLocalVolumes(listing: listing)   // before the renderers start
        let afterStall = stallRetry.afterStall(formatReopens: formatReopens)
        let attachable = attachableLocal(nowS: now)
        giveFirstRows(attachable.intersection(listed), airplay: false)
        let applied = LocalOutputSync.apply(enabled: attachable, listing: listing,
                                            to: engine,
                                            bound: localBoundDevices, relinked: { noteRelinked($0) },
                                            holdBacks: localHoldBackTargets(), gain: { effectiveGain($0) })
        for (uid, holdBack) in applied.attached {
            localHoldBacks[uid] = holdBack
            localVolumeMemory.started(uid)
            goneNotices.started(uid)
            startWait.attached(uid, nowS: now)
            // A disconnected notice stays until the reopened stream has played 5 s (S334).
            if !stallRetry.lost.contains(uid), !runawayRetry.struggling.contains(uid) {
                clearNotices([SpeakerKey.make(id: uid, airplay: false)])
            }
            if let device = listing.first(where: { $0.uid == uid }) { noteFreshLinkStart(uid, device) }
            if let refusedS = refusalRetry.started(uid, nowS: now) {
                DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)) started after its device refused it for "
                    + String(format: "%.1f", refusedS) + " s")
            }
            if afterStall.contains(uid) {
                stallRetry.started(uid, nowS: now)
                if stallRetry.lost.contains(uid) { scheduleStallRetry(atS: now + OutputStallRetry.trialS) }
                DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)) reopened after a stall, "
                    + "hold-back \(Int(holdBack.rounded())) ms")
            } else if formatReopens.contains(uid) {
                DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)) reopened in its device's new format, "
                    + "hold-back \(Int(holdBack.rounded())) ms")
            }
        }
        if !applied.attached.isEmpty {
            DispatchQueue.main.asyncAfter(deadline: .now() + OutputRefusalRetry.lostAfterS + 0.1) { [weak self] in
                self?.checkStartWaits()
            }
        }
        // A start refused after a stall (another app holding the device in hog
        // mode refuses every start) is a stall in a row: the speaker stays on (S334).
        var failures: [LocalOutputSync.Failure] = []
        for failure in applied.failures {
            localVolumeMemory.startRefused(failure.uid)
            switch stallRetry.failed(failure, afterStall: afterStall.contains(failure.uid), nowS: now) {
            case .retry(let retryAt):
                DebugTrace.log("[AudioSync] output \(engine.outputNumber(failure.uid)) not reopened after a stall: "
                    + "its device refused the start; trying again in \(Int(OutputStallRetry.retryEveryS)) s")
                scheduleStallRetry(atS: retryAt)
            case .refused(let refusal):
                outputRefused(failure.uid, refusal, busy: failure.busy, nowS: now)
            case .hard:
                failures.append(failure)
            }
        }
        for uid in applied.detached {
            localHoldBacks[uid] = nil
            freshLinks.cancel(uid: uid)
        }
        // Only running outputs keep a bound ID; a lost or stopped one gets a new one when it starts.
        let running = Set(engine.activeOutputUIDs)
        localBoundDevices = localBoundDevices.filter { running.contains($0.key) }.merging(applied.devices) { $1 }

        // A speaker that won't start is switched off: it no longer holds the
        // others back, and the next reconcile doesn't try it again.
        let report = LocalOutputSync.report(failures, enabled: enabledLocal, origin: origin)
        if let report { enabledLocal = report.enabled }
        retimeLocalOutputs()   // a joined, left or failed output can move the others' hold-back (S177)
        followOwnOutput()
        if !applied.restarted.isEmpty { checkBriefLosses() }   // their held start leads go once due (S328)

        guard let report else { return }
        if report.alertNames != nil {   // the failures' names, for a click of the user's
            let shown = failures.map { shownName(local: $0.uid, system: $0.deviceName) }
            let rate = LocalOutputSync.sharedRefusedRate(failures)
            showAlert(text.outputCouldNotStart(names: shown, refusedCaptureRate: rate),
                      style: .warning)
        }
        for failure in report.notices {   // one notice per speaker, so each one clears by itself
            postNotice(text.outputCouldNotStart(names: [shownName(local: failure.uid, system: failure.deviceName)],
                                                refusedCaptureRate: failure.refusedCaptureRate),
                       subject: SpeakerKey.make(id: failure.uid, airplay: false),
                       shortName: text.speakerFailedNoticeName(shownName(local: failure.uid, system: failure.deviceName)))
        }
        stopIfIdle()   // the failed speaker may have been the only output
        pushModel()
    }

    /// The engine dropped local output `uid`, whose render callback stopped
    /// (S334). A first stall reopens at the sync that follows; a stall before
    /// the reopened stream played 5 s waits 10 s per try, the speaker on.
    func outputStalled(_ uid: String) {
        let wasLost = stallRetry.lost.contains(uid)
        let step = stallRetry.stalled(uid, nowS: ProcessInfo.processInfo.systemUptime)
        guard case .retry(let atS) = step else { return }
        if !wasLost {   // once, so a dismissed notice stays dismissed through the retries
            postNotice(text.outputLost(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerLostNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
        }
        DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)) stalled again before playing "
            + "\(Int(OutputStallRetry.trialS)) s; trying again every \(Int(OutputStallRetry.retryEveryS)) s")
        scheduleStallRetry(atS: atS)
    }

    /// Local output `uid` ran away (S347): the first time, or 30 s after its
    /// latest reopen, its stream ends and opens again; a second time within
    /// those 30 s it plays on and gets the struggling notice, once.
    func outputRanAway(_ uid: String, percent: Int) {
        switch runawayRetry.ranAway(uid, nowS: ProcessInfo.processInfo.systemUptime) {
        case .reopen:
            engine.dropRunaway(uid, percent: percent)
        case .notice:
            postNotice(text.outputLinkStruggling(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerStrugglingNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
            DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)) ran away again within "
                + "\(Int(OutputRunawayRetry.noticeWithinS)) s of its reopen: \(percent)% of its callbacks starved; "
                + "it plays on with the struggling notice")
        case .quiet:
            break
        }
    }

    /// The listed device of output `uid` refused its start (S331): the speaker
    /// stays on and is tried again every 3 s; past 30 s it gets the notice of
    /// a speaker whose device left the list (S68); one another process holds
    /// gets the busy notice at once instead.
    private func outputRefused(_ uid: String, _ refusal: String, busy: Bool, nowS: Double) {
        let wasBusy = refusalRetry.busy(uid)
        let step = refusalRetry.refused(uid, nowS: nowS, busy: busy)
        let number = engine.outputNumber(uid)
        switch step.tell {
        case .refused?:
            if wasBusy {
                goneNotices.started(uid)
                clearNotices([SpeakerKey.make(id: uid, airplay: false)])
            }
            goneNotices.deviceGone(uid)   // for the notice, should its device leave the list
            DebugTrace.log("[AudioSync] output \(number) refused by its device (\(refusal)); "
                + "trying again every \(Int(OutputRefusalRetry.retryEveryS)) s")
        case .lost?:
            goneNotices.refusedLost(uid)
            postNotice(text.outputLost(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerLostNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
            DebugTrace.log("[AudioSync] output \(number) still refused after \(Int(OutputRefusalRetry.lostAfterS)) s; "
                + "counted as lost, still trying every \(Int(OutputRefusalRetry.retryEveryS)) s")
        case .busy?:
            goneNotices.refusedLost(uid)
            postNotice(text.outputBusy(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerBusyNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
            DebugTrace.log("[AudioSync] output \(number) refused: another process holds its device (\(refusal)); "
                + "busy notice up, trying again every \(Int(OutputRefusalRetry.retryEveryS)) s")
        case nil:
            break
        }
        scheduleStallRetry(atS: step.retryAtS)
    }

    /// A speaker whose device start hasn't returned for 30 s gets the notice
    /// of one whose device left the list (S331).
    private func checkStartWaits() {
        let waiting = enabledLocal.intersection(engine.activeOutputUIDs).subtracting(engine.startedOutputUIDs)
        for uid in startWait.due(waiting: waiting, nowS: ProcessInfo.processInfo.systemUptime) {
            goneNotices.refusedLost(uid)
            postNotice(text.outputLost(name: shownName(local: uid, system: localDevices[uid]?.name ?? "")),
                       subject: SpeakerKey.make(id: uid, airplay: false),
                       shortName: text.speakerLostNoticeName(shownName(local: uid, system: localDevices[uid]?.name ?? "")))
            DebugTrace.log("[AudioSync] output \(engine.outputNumber(uid)): its device start hasn't returned for "
                + "\(Int(OutputRefusalRetry.lostAfterS)) s; counted as lost, the start still waits")
        }
    }

    /// The device of a local output started.
    func outputsStarted() {
        let ended = startWait.started(Set(engine.startedOutputUIDs))
        ended.forEach { goneNotices.started($0) }
        clearNotices(ended.map { SpeakerKey.make(id: $0, airplay: false) })
        followOwnOutput()
    }

    /// A sync just after uptime `atS`, when a held output may start again.
    private func scheduleStallRetry(atS: Double) {
        let wait = max(atS - ProcessInfo.processInfo.systemUptime, 0) + 0.1
        DispatchQueue.main.asyncAfter(deadline: .now() + wait) { [weak self] in
            self?.syncLocalOutputs(origin: .automatic)
        }
    }

    /// Output `uid`'s link dropped and came back while its UID stayed listed:
    /// its next start is on a fresh link (S325) and its start check may reopen again.
    func noteRelinked(_ uid: String) {
        freshLinks.relinked(uid: uid, now: ProcessInfo.processInfo.systemUptime)
        OutputFormatWatch.startReopens.relinked(uid)
    }

    /// A Bluetooth output that started on a link that just came up gets one
    /// quiet restart (S325); every Bluetooth start logs the decision.
    private func noteFreshLinkStart(_ uid: String, _ device: AudioDevices.Device) {
        let bluetooth = BluetoothIOBuffer.isBluetooth(transport: device.transport)
        if bluetooth, freshLinks.takeReseat(uid: uid, session: session, now: ProcessInfo.processInfo.systemUptime) {
            let before = localHoldBacks   // this sync re-times the others after its starts
            DispatchQueue.main.async { [weak self] in self?.reseatOthers(around: uid, before: before) }
        }
        switch freshLinks.decide(uid: uid, bluetooth: bluetooth, now: ProcessInfo.processInfo.systemUptime,
                                 session: session) {
        case .notBluetooth:
            return
        case .settled:
            DebugTrace.log("[AudioSync] fresh link: Bluetooth output \(uid) started as is, its link is not new")
        case .restart(let age):
            DebugTrace.log("[AudioSync] fresh link: Bluetooth output \(uid) started \(String(format: "%.1f", age)) s "
                + "after its device appeared; one quiet restart in \(FreshLinkWatch.restartAfterS) s")
            guard let ticket = freshLinks.pendingTicket(uid: uid) else { return }
            DispatchQueue.main.asyncAfter(deadline: .now() + FreshLinkWatch.restartAfterS) { [weak self] in
                self?.restartOnSettledLink(uid, ticket: ticket)
            }
        }
    }

    /// Imitates the switch-off and on that put a Bluetooth speaker back in time
    /// (S325, cause open): every other running output gets its current
    /// hold-back again, so one fade and a fresh read point.
    private func reseatOthers(around uid: String, before: [String: Double]) {
        guard engine.isRunning else { return }
        let calls = FreshLinkWatch.reseats(of: uid, running: engine.activeOutputUIDs, holdBacks: localHoldBacks,
                                           before: before)
        guard !calls.isEmpty else { return }
        let others = calls.keys.sorted()
        for other in others {
            DebugTrace.log("[AudioSync] re-seat for Bluetooth output \(uid), before: \(engine.seatNote(uid: other))")
        }
        for other in others { engine.setDelay(uid: other, ms: calls[other] ?? 0) }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self else { return }
            for other in others {
                DebugTrace.log("[AudioSync] re-seat for Bluetooth output \(uid), after: \(self.engine.seatNote(uid: other))")
            }
        }
    }

    /// Fades output `uid` out like a switch-off, keeps it off the sync until
    /// the fade has played and the link has rested, then lets the next sync
    /// start it again at its current delay and gain. The other outputs keep
    /// playing untouched.
    private func restartOnSettledLink(_ uid: String, ticket: Int) {
        guard freshLinks.begin(uid: uid, ticket: ticket, session: session) else { return }
        guard engine.isRunning, engine.activeOutputUIDs.contains(uid) else {
            freshLinks.release(uid: uid)
            DebugTrace.log("[AudioSync] fresh link: restart of Bluetooth output \(uid) dropped, it is not playing")
            return
        }
        let device = localBoundDevices[uid]
        localHoldBacks[uid] = nil
        localBoundDevices[uid] = nil
        engine.detachOutputs(uids: [uid], keepingLeads: true) { [weak self] in
            DispatchQueue.main.asyncAfter(deadline: .now() + FreshLinkWatch.rejoinPauseS) {
                guard let self else { return }
                // Our restart stops only our own unit; the line below tests the guess that a device
                // another process keeps running never drops its link.
                let running = device.flatMap(OutputRenderer.isRunningSomewhere)
                    .map { $0 ? "yes" : "no" } ?? "unreadable"
                DebugTrace.log("[AudioSync] fresh link: restarting Bluetooth output \(uid); "
                    + "its device still running somewhere during the rest: \(running)")
                self.freshLinks.release(uid: uid)
                self.syncLocalOutputs(origin: .automatic)
                if !self.engine.activeOutputUIDs.contains(uid) { self.freshLinks.dropReseat(uid: uid) }
                self.checkBriefLosses()   // its held start lead goes once due (S328)
            }
        }
    }

    /// AudioSync's own sender's speakers follow the switches, each at its own
    /// volume (`syncNativeSpeakers`).
    func applyAirPlaySelection() {
        syncNativeSpeakers()
    }
}
