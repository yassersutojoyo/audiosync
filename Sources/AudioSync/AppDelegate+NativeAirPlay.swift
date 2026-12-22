import AppKit
import CAudioSyncCore

// The AirPlay sender, AudioSync's own: the AirPlay rows come from its
// discovery under `NativeAirPlayID`s (what an older version saved under a
// receiver's bundled-engine ID, switched on, its volume, its groups and
// auto-connect, moves to its native ID when discovery first reports it,
// S204), the switches, volumes and master reach its speakers, the user's
// click pairs an Apple TV or asks for a password, and their errors become
// notices.

extension AppDelegate {

    /// The switched-on AirPlay speakers the sender can play to: one saved as
    /// on under an older version's ID that discovery hasn't moved yet doesn't
    /// start or hold up streaming (`NativeAirPlayID.playable`).
    var playableAirPlay: Set<String> {
        NativeAirPlayID.playable(enabledAirPlay)
    }

    /// From every AirPlay reconcile (at launch, after a wake, on Refresh
    /// Devices or Retry, when a restart falls due, and from the 30 s safety
    /// net, S101): the first one starts the sender and its discovery, and the
    /// one due `NativeSenderStarts.retrySpacing` after a failed start starts
    /// it again (`NativeSenderStarts`); later ones make its speakers match the
    /// switches, which the switches' clicks and the sender's events already
    /// do. On quit or an exit signal, `runQuitSteps` tears it down
    /// (`NativeAirPlay.shutdown`).
    func reconcileNativeAirPlay() {
        guard nativeAirPlay != nil else {
            if nativeStarts.mayStart(at: Date()) { startNativeAirPlay() }
            return
        }
        syncNativeSpeakers(reconcile: true)
        pushModel()
    }

    private func startNativeAirPlay() {
        let native = NativeAirPlay(
            onChange: { [weak self] change in self?.nativeReceiverChanged(change) },
            onEvent: { [weak self] event, outcome in self?.nativeSpeakerEvent(event, outcome) })
        native.onRemote = { [weak self] command in self?.sendTransport(command) }
        native.onOffsetsMoved = { [weak self] in self?.syncNetworkHoldBacks() }   // the AirPlay-ahead amount (S401)
        native.demandPeak = { [weak self] in self?.engine.takeDemandPeak() }
        native.onDemand = { [weak self] receiver, letGo, taken in self?.nativeDemand(receiver, letGo: letGo, taken: taken) }
        native.onDemandPlaying = { [weak self] playing in self?.castSender?.setQuiet(!playing) }   // C141
        let saved = store.load()
        native.model.standby = AirPlayStandby(recognized: saved.standbyRecognized, hintShown: saved.standbyHintShown)
        native.model.restoreNames(saved.standbyNames)
        native.standbyWanted = { [weak self] receiver in
            guard let self else { return false }
            return self.engine.isRunning && self.enabledAirPlay.contains(NativeAirPlayID.app(receiver))
        }
        native.standbySwitchedOn = { [weak self] receiver in
            self?.enabledAirPlay.contains(NativeAirPlayID.app(receiver)) ?? false
        }
        native.onStandbyMarks = { [weak self] recognized, hintShown in
            self?.store.save(ids: recognized, forKey: Keys.standbyRecognized)
            self?.store.save(ids: hintShown, forKey: Keys.standbyHintShown)
            let marked = recognized.union(hintShown)
            let names = self?.nativeAirPlay?.model.names.filter { marked.contains($0.key) } ?? [:]
            self?.store.save(standbyNames: names)
        }
        nativeAirPlay = native   // reconciles meanwhile don't start a second one
        sendPlayback()
        native.setZones(nativeZoneVolumes())
        let airPlay2On = AppSettings.airPlay2On(environment: ProcessInfo.processInfo.environment)
        // Under the AirPlay 2 flag the path is on and preferred (S312).
        let airPlay2Line = asc_airplay2_auto()
            ? ", AirPlay 2 on by the flag, preferred"
            : (airPlay2On ? ", AirPlay 2 on" : ", AirPlay 2 off")
        native.start(master: systemMaster.position(for: nil)) { [weak self] started in
            DebugTrace.log("[AudioSync] native AirPlay: "
                + (started ? "the sender and its discovery started" : "the sender or its discovery could not start")
                + airPlay2Line)
            self?.nativeStartFinished(native, started: started)
        }
        native.model.runMarks = nativeRunMarks
        // Queued after `start`, whose block creates the sender they go to.
        for id in nativeRunMarks.passwords { native.setPassword(id, nativePasswords[id]) }
        for id in nativeRunMarks.credentialsTurnedDown { native.markCredentialsTurnedDown(id) }
        native.setReleaseMinutes(store.load().releaseAfterMinutes)
    }

    /// The core lets a switched-on speaker go, yielded to another sender or
    /// released when nothing plays, or takes it back, which starts it again
    /// from a removal as a switch off and on does (S482, S483). Its row
    /// keeps its switch; one switched off meanwhile is passed over.
    func nativeDemand(_ receiver: String, letGo: Bool, taken: Bool) {
        if let cast = CastID.device(receiver) { return castDemand(cast, letGo: letGo, taken: taken) }
        guard let native = nativeAirPlay else { return }
        guard enabledAirPlay.contains(NativeAirPlayID.app(receiver)) else { return native.switchedOff(receiver) }
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(receiver)) " + (letGo ? "let go" : "taken back"))
        native.model.letGo.insert(receiver)
        if taken { native.model.taken.insert(receiver) } else { native.model.taken.remove(receiver) }
        syncNativeSpeakers()
        if !letGo {
            native.model.letGo.remove(receiver)
            syncNativeSpeakers()
        }
        pushModel()
    }

    /// A failed start left nothing running: the sender goes, the user hears
    /// about it once, and the reconcile that falls due
    /// `NativeSenderStarts.retrySpacing` later starts it again (armed by the
    /// model update below, `scheduleDueReconcile`). A start that works clears
    /// that notice. A finish for a replaced sender, or during a quit (which
    /// keeps `nativeAirPlay` set), is ignored: browsing has already stopped.
    private func nativeStartFinished(_ native: NativeAirPlay, started: Bool) {
        guard nativeAirPlay === native, !Self.exiting.load(ordering: .relaxed) else { return }
        let news = nativeStarts.finished(started: started, at: Date())
        if started {
            clearNotices([Notice.airplaySender, Notice.airplayPtp])   // a new sender binds PTP anew
            ptpPortNotice = PtpPortNotice()
            let pairingsAtStart = pairingsWrites.atStart(openedUnsaved: native.pairingsNotSaved)
            if pairingsAtStart == .clear {
                clearNotices([Notice.pairings])
            } else if pairingsAtStart == .post,
                      !appModel.notices.items.contains(where: { $0.subject == Notice.pairings }) {
                postNotice(text.nativeAirPlayPairingsNotSaved, subject: Notice.pairings,
                           shortName: text.pairingsNotSavedNoticeName)
            }
            if native.pairingsIgnored, !pairingsIgnoredPosted {
                pairingsIgnoredPosted = true
                postNotice(text.nativeAirPlayPairingsIgnored, subject: Notice.pairingsIgnored,
                           shortName: text.pairingsIgnoredNoticeName)
            }
            resendTrackInfo()   // a new sender knows nothing of what plays
            if let join = castModel.policyJoin() {
                native.demandSwitchedOn(join.appID)
                if join.waiting { native.demandTaken(join.appID) }
            }
            // Its discovery raised the Local Network prompt, if any: the
            // probe may ask now, and an empty list counts from here.
            airplayEmptySince = native.model.rows(enabled: enabledAirPlay).isEmpty ? Date() : nil
            updateLocalNetworkProbe(senderRunning: true)
        } else {
            nativeAirPlay = nil
            castPolicyGone()
            if news {
                notify(text.nativeAirPlayStopped, origin: .automatic, subject: Notice.airplaySender,
                       shortName: text.airPlayStoppedNoticeName)
            }
            stopNativeLocalNetworkProbe()
        }
        retimeLocalOutputs()   // L is known now
        pushModel()
    }

    private func nativeReceiverChanged(_ change: NativeReceiverChange) {
        DebugTrace.log(change.logLine)
        switch change {
        case .appeared(let receiver), .changed(let receiver): migrateSavedSpeakerIDs(to: receiver)
        case .gone: break
        }
        refreshNativeRows()
    }

    /// What was saved under the bundled engine's output ID of `receiver`
    /// (switched on, its volume, its groups, zones and presets, auto-connect,
    /// its name and hidden entry) moves to its native ID, before its row
    /// appears (S204). Nothing is left to move afterwards, so this runs for
    /// every receiver discovery reports.
    private func migrateSavedSpeakerIDs(to receiver: NativeReceiver) {
        let saved = SpeakerIDMigration.Saved(enabledAirPlay: enabledAirPlay, airplayVolumes: airplayVolume,
                                             groups: groups, autoConnect: autoConnect, zones: zones,
                                             presets: presets, names: speakerNames, hidden: hiddenSpeakers)
        let renames = SpeakerIDMigration.renames(saved, receivers: [receiver.id])
        guard !renames.isEmpty else { return }
        for old in renames.keys.sorted() {
            DebugTrace.log("[AudioSync] native AirPlay: settings saved under the bundled engine's ID \(old) now belong to \(receiver.name) (\(receiver.id))")
        }
        let migrated = SpeakerIDMigration.apply(renames, to: saved)
        hiddenSpeakers = migrated.hidden
        speakerNames = migrated.names
        airplayVolume = migrated.airplayVolumes
        groups = migrated.groups
        zones = migrated.zones
        presets = migrated.presets
        autoConnect = migrated.autoConnect
        enabledAirPlay = migrated.enabledAirPlay
        for (old, new) in renames {
            metSpeakers.moved(SpeakerKey.make(id: old, airplay: true), to: SpeakerKey.make(id: new, airplay: true))
        }
    }

    private func nativeSpeakerEvent(_ event: NativeSpeakerEvent, _ outcome: NativeAirPlayOutcome?) {
        let names = nativeAirPlay?.model.names ?? [:]
        DebugTrace.log(event.logLine { names[$0] })
        if let saved = event.pairingsSaved { pairingsWritten(saved) }
        if let outcome { nativeOutcome(outcome) }
        closeWithdrawnPrompt()   // its pairing may have ended underneath
    }

    /// A write of the pairings file worked or failed (S224), as on Windows.
    private func pairingsWritten(_ saved: Bool) {
        switch pairingsWrites.written(saved, openedUnsaved: nativeAirPlay?.pairingsNotSaved ?? false) {
        case .post?:
            postNotice(text.nativeAirPlayPairingsNotSaved, subject: Notice.pairings,
                       shortName: text.pairingsNotSavedNoticeName)
        case .clear?:
            clearNotices([Notice.pairings])
        case nil:
            break
        }
    }

    /// Acts on what the native model decided.
    private func nativeOutcome(_ outcome: NativeAirPlayOutcome) {
        switch outcome {
        case .playingChanged(let id, let playing):
            if playing {
                // Playing: whatever went wrong is over.
                clearNotices([SpeakerKey.make(id: id, airplay: true)])
                updatePtpPortNotice { $0.playing(id) }
                // It plays with credentials an earlier pairing stored: a
                // pairing still under way for it is no longer needed.
                if let receiver = NativeAirPlayID.receiver(id) { nativeAirPlay?.cancelPairing(receiver) }
            }
            refreshNativeRows()   // a lapsed receiver that stops playing keeps its row but stops holding locals back
        case .turnOff(let id, let reason):
            turnOffNativeSpeaker(id, reason: reason, origin: .automatic)
        case .latencyChanged:
            retimeLocalOutputs()   // L = L_s + A follows the new L_s (S178)
            pushModel()   // and so does the AirPlay delay field (S181)
        case .senderFailed:
            nativeSenderFailed()
        case .startPairing(let receiver):
            startNativePairing(receiver)
        case .cancelPairing(let receiver):
            nativeAirPlay?.cancelPairing(receiver)
        case .prompt:
            // Not from inside the event loop: a prompt runs modally.
            PromptStart.later { [weak self] in self?.showNextNativePrompt() }
        case .paired(let id):
            everyTimeGuard.paired(id)
            clearNotices([SpeakerKey.make(id: id, airplay: true)])
            joinAfterPrompt()   // with its new credentials
            pushModel()
        case .waiting(let id, let reason):
            if let reason {
                let name = shownName(airPlay: id)
                postNotice(reason == .ptpOtherNetwork ? text.nativeAirPlayPtpOtherNetwork(name: name)
                                                      : text.nativeAirPlayTooManyAirPlay2(name: name),
                           subject: SpeakerKey.make(id: id, airplay: true),
                           title: text.nativeAirPlayWaitingTitle(name: shownName(airPlay: id)))
            } else {
                clearNotices([SpeakerKey.make(id: id, airplay: true)])
            }
            pushModel()   // the row says it waits, or no longer
        case .volumeChanged(let id, let position, let level):
            guard let receiver = NativeAirPlayID.receiver(id),
                  nativeAirPlay?.volumeEvents.applies(receiver) == true else { return }
            airplayVolume[id] = position
            airplayHeldLevel[id] = nativeAirPlay?.volumeEvents.held(receiver, level: level, zone: airPlayZoneVolume(id))
            pushModel()
        case .ptpPortsTaken:
            updatePtpPortNotice { $0.reported() }
        case .ptpPortsFree:
            updatePtpPortNotice { $0.portsFree() }
        case .unannouncedChanged:
            pushModel()   // the row says it is off the network, or no longer
        case .reconnecting(let id, let problem):
            let subject = SpeakerKey.make(id: id, airplay: true)
            if let problem {
                let name = shownName(airPlay: id)
                postNotice(text.nativeAirPlayRetrying(problem, name: name), subject: subject,
                           title: text.nativeAirPlayReconnectingTitle(name: name))
            } else {
                clearNotices([subject])
            }
            pushModel()   // the row says it reconnects, or that it is off the network
        }
    }

    /// Posts or clears the PTP port notice when `change` flips whether it
    /// shows, and posts it anew when `change` raises it while it shows, in
    /// case it was dismissed.
    private func updatePtpPortNotice(_ change: (inout PtpPortNotice) -> Void) {
        let (was, raises) = (ptpPortNotice.shown, ptpPortNotice.raises)
        change(&ptpPortNotice)
        let shown = ptpPortNotice.shown
        if shown && (!was || ptpPortNotice.raises != raises) {
            postNotice(text.nativeAirPlayPtpPortsTaken, subject: Notice.airplayPtp, shortName: text.ptpPortsNoticeName)
        } else if was && !shown {
            clearNotices([Notice.airplayPtp])
        }
    }

    // MARK: Pairing and passwords

    /// The user switched these native speakers on themselves (app IDs,
    /// already switched on): each is a new attempt, which may start a PIN
    /// pairing or ask for a password (`NativeAirPlayModel.turnedOnByUser`).
    /// Call before the sender's speakers follow the switches, so a speaker
    /// that pairs or prompts waits instead of going off.
    func beginNativeAttempts(_ ids: [String]) {
        everyTimeGuard.turnedOnByHand(ids)
        guard let native = nativeAirPlay else { return }
        for id in ids {
            guard let receiver = NativeAirPlayID.receiver(id) else { continue }
            endNativeAttempt(id)   // an attempt still under way ends first
            if let outcome = native.model.turnedOnByUser(receiver) { nativeOutcome(outcome) }
        }
        closeWithdrawnPrompt()
    }

    /// The stream ended (stopped, the sender failed, or the Mac sleeps): a
    /// speaker that asks for a code every time and was switched on by hand
    /// goes off with the needs-a-PIN notice, since left on it would play
    /// nothing in the next stream (S223). One whose pairing or prompt is
    /// still open stays on and its pairing goes on: paired, it stays on;
    /// failed, it goes off with that notice. `model` is a failed sender's.
    func endNativePinSessions(_ cause: StreamEnd, streaming: Bool, midRebuild: Bool = false,
                              model: NativeAirPlayModel? = nil) {
        guard let model = model ?? nativeAirPlay?.model else { return }
        for off in everyTimeGuard.streamEnded(cause, streaming: streaming, midRebuild: midRebuild,
                                              model: model, enabled: enabledAirPlay) {
            turnOffNativeSpeaker(off.id, reason: off.reason, origin: .automatic)
        }
    }

    /// The native speaker `id` (app ID) was switched off: its attempt ends,
    /// its prompt is dropped, and a pairing under way stops, since the
    /// sender would otherwise wait for its PIN forever.
    func endNativeAttempt(_ id: String) {
        everyTimeGuard.switchedOff(id)
        guard let receiver = NativeAirPlayID.receiver(id), let native = nativeAirPlay else { return }
        let members = native.model.membersPairing(for: receiver)
        if native.model.turnedOff(receiver) { native.cancelPairing(receiver) }
        members.forEach(native.cancelPairing)
        closeWithdrawnPrompt()
    }

    /// Starts a PIN pairing with `receiver`. A speaker of it still in the
    /// sender (its stored pairing was turned down) leaves first and joins
    /// again once paired; a pairing that can't start turns the speaker off.
    private func startNativePairing(_ receiver: String) {
        guard let native = nativeAirPlay else { return }
        if native.model.states[receiver] != nil { native.remove(receiver) }
        if let target = native.model.promptTargets[receiver], native.model.states[target] != nil { native.remove(target) }
        DebugTrace.log("[AudioSync] native AirPlay: pairing with \(nativeLabel(receiver))")
        native.startPairing(receiver) { [weak self, weak native] started in
            guard !started, let self, let native, self.nativeAirPlay === native,
                  let outcome = native.model.pairingNotStarted(receiver) else { return }
            self.nativeOutcome(outcome)
        }
    }

    /// Shows the next queued PIN or password prompt, one at a time
    /// (`codePromptBusy`), and acts on the answer. The PIN or password goes to the sender only, never to a log.
    private func showNextNativePrompt() {
        guard !codePromptBusy, let native = nativeAirPlay, let prompt = native.model.nextPrompt() else { return }
        let id = NativeAirPlayID.app(prompt.id)
        // Not listed yet, the speaker still goes by the user's name if it has one.
        let name = airplayNames[id] == nil
            ? speakerNames.renamed(key: SpeakerKey.make(id: id, airplay: true)) ?? native.model.names[prompt.id] ?? prompt.id
            : shownName(airPlay: id)
        let message: String
        switch (prompt.password, prompt.wrong) {
        case (true, false): message = text.pairPasswordMessage(name: name)
        case (true, true): message = text.pairWrongPasswordMessage(name: name)
        case (false, false): message = text.nativePairPINMessage(name: name,
                                                                 everyTime: native.model.asksEveryTime(prompt.id))
        case (false, true): message = text.nativePairWrongPINMessage(name: name)
        }
        DebugTrace.log("[AudioSync] native AirPlay: asking for the \(prompt.password ? "password" : "PIN") of \(nativeLabel(prompt.id))"
            + (prompt.wrong ? " again" : ""))
        codePromptBusy = true
        let code = runCodePrompt(name: name, password: prompt.password, message: message)
        codePromptBusy = false
        // A sender that stopped meanwhile took its pairings and prompts with it.
        if nativeAirPlay === native { nativeAnswered(native, prompt, code: code) }
        PromptStart.later { [weak self] in self?.showNextNativePrompt() }
    }

    /// Closes the open prompt once nobody waits for its answer
    /// (`NativeAirPlayModel.withdrawPrompt`): its pairing failed or ended
    /// underneath, or the speaker went off or plays. It returns as
    /// cancelled, which is then no answer, and a notice says why the
    /// speaker went off, if it did, instead of a PIN typed late going
    /// nowhere. Called after everything that can end what a prompt waits for.
    private func closeWithdrawnPrompt() {
        guard codePromptBusy, let prompt = nativeAirPlay?.model.withdrawPrompt() else { return }
        DebugTrace.log("[AudioSync] native AirPlay: the \(prompt.password ? "password" : "PIN") prompt for \(nativeLabel(prompt.id)) is taken back: nothing waits for it any more")
        closeCodePrompt()
    }

    /// The speaker a typed PIN or password was for joins; streaming that
    /// stopped while its prompt was open starts again (S223).
    private func joinAfterPrompt() {
        if StreamingPolicy.startsStreaming(turnedOn: true, streaming: engine.isRunning) {
            startEngine(origin: .user)
        } else {
            syncNativeSpeakers()
        }
    }

    /// Hands the user's answer to `prompt` (nil: Cancel) to the sender.
    private func nativeAnswered(_ native: NativeAirPlay, _ prompt: NativePrompt, code: String?) {
        let receiver = prompt.id
        // A member's password answers its target's attempt (P176).
        let target = native.model.promptTargets[receiver]
        switch native.model.answered(prompt, code: code) {
        case .submitPin:
            guard let pin = code else { return }
            native.submitPin(receiver, pin: pin) { [weak self, weak native] taken in
                guard !taken, let self, let native, self.nativeAirPlay === native,
                      let outcome = native.model.pinNotTaken(receiver) else { return }
                self.nativeOutcome(outcome)
            }
        case .sendPassword(let pair):
            native.setPassword(receiver, code)
            nativePasswords[receiver] = code
            if pair {
                startNativePairing(receiver)
            } else {
                // A session it turned down starts again, now with the password.
                let restarts = target ?? receiver
                if native.model.states[restarts] != nil { native.remove(restarts) }
                joinAfterPrompt()
            }
        case .askAgain:
            break   // queued again: the next prompt is this one
        case .turnOff(let reason):
            turnOffNativeSpeaker(NativeAirPlayID.app(target ?? receiver), reason: reason, origin: .automatic)
        case .ignore:
            break
        }
        pushModel()
    }

    /// The sender stopped after an internal error: it goes (torn down off
    /// the main queue), its rows with it, and the AirPlay section and a
    /// notice show it as failed, both with Retry. The switches stay as
    /// they are, so the speakers rejoin once a new sender runs, except one
    /// whose password prompt or PIN pairing it took (`EveryTimeGuard.streamEnded`).
    private func nativeSenderFailed() {
        guard let native = nativeAirPlay else { return }
        DebugTrace.log("[AudioSync] native AirPlay: the sender stopped after an internal error; Retry starts a new one")
        nativeAirPlay = nil
        castPolicyGone()
        nativeStarts.senderFailed()
        nativeRunMarks = native.model.runMarks
        // Nothing starts or retries a speaker once its sender is gone.
        clearNotices(native.model.states.keys.filter { native.model.clearsNoticeOnRemoval($0) }
            .map { SpeakerKey.make(id: NativeAirPlayID.app($0), airplay: true) })
        native.discard()
        if codePromptBusy { closeCodePrompt() }   // its prompt went with it
        airplayOrder = []
        stopNativeLocalNetworkProbe()
        postNotice(text.nativeAirPlayStopped, subject: Notice.airplaySender, shortName: text.airPlayStoppedNoticeName)
        retimeLocalOutputs()   // no native speaker is chosen any more
        endNativePinSessions(.senderFailed, streaming: engine.isRunning, model: native.model)
        pushModel()
    }

    /// No sender runs: the Local Network probe stops, and no empty list counts.
    private func stopNativeLocalNetworkProbe() {
        airplayEmptySince = nil
        updateLocalNetworkProbe(senderRunning: false)
    }

    /// Retry after the sender stopped: a new one starts now.
    func retryNativeAirPlay() {
        DebugTrace.log("[AudioSync] native AirPlay: Retry")
        nativeStarts.retry()
        clearNotices([Notice.airplaySender])
        reconcileNativeAirPlay()
    }

    /// Copies the native sender's list into the AirPlay rows, then lets the
    /// speakers, local delays and auto-connect follow.
    func refreshNativeRows() {
        guard let native = nativeAirPlay else { return }
        let wasOn = enabledAirPlay
        let adoption = adoptNativeRows(native.model, stopped: false)
        retimeLocalOutputs()   // also when only a speaker's playing state changed
        turnOffAppearedAsking(adoption.asking)
        syncNativeSpeakers()
        autoConnect(adoption.joinable.map { SpeakerKey.make(id: $0, airplay: true) })
        // One that asks for a code every time went off, maybe the last one on.
        if !wasOn.isSubset(of: enabledAirPlay) { stopIfIdle() }
        pushModel()
    }

    /// Sets the AirPlay rows, names and access from `model`; returns the
    /// adoption, whose new rows are for auto-connect (none if `stopped`).
    /// One that asks for a code every time goes off unless switched on by hand.
    private func adoptNativeRows(_ model: NativeAirPlayModel, stopped: Bool) -> NativeRowsAdoption {
        let adoption = model.adopt(enabled: enabledAirPlay, known: airplayOrder, stopped: stopped,
                                   everyTime: &everyTimeGuard)
        let rows = adoption.rows
        for id in rows {
            guard let receiver = NativeAirPlayID.receiver(id) else { continue }
            if let name = model.names[receiver] { airplayNames[id] = name }
            airplayAccess[id] = model.access(receiver) ?? .open
        }
        for id in adoption.turnOff {
            enabledAirPlay.remove(id)
            nativeSwitchedOff(id)
            everyTimeGuard.switchedOff(id)
            DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(NativeAirPlayID.receiver(id) ?? id)) stays off, it asks for a code every time")
        }
        airplayOrder = rows
        metSpeakers.listed(rows.map { SpeakerKey.make(id: $0, airplay: true) })
        nativeAirPlay?.model.appearanceSeen(adoption.asking.map(\.id))
        updatePtpPortNotice { $0.listed(rows) }
        airplayEmptySince = rows.isEmpty ? (airplayEmptySince ?? Date()) : nil
        return adoption
    }

    /// Auto-connect switches on a speaker that appeared asking for a PIN or
    /// a password, or unable to play, and it goes off at once with why, as
    /// on Windows (S349).
    private func turnOffAppearedAsking(_ asking: [NativeAirPlayPlan.TurnOff]) {
        guard !LaunchAutoConnect.skipped else { return }
        for off in asking {
            let id = NativeAirPlayID.app(off.id)
            guard !hiddenSpeakers.autoConnecting([SpeakerKey.make(id: id, airplay: true)], marked: autoConnect).isEmpty
            else { continue }
            // One that can't play has no row, which would have named it.
            if let name = nativeAirPlay?.model.names[off.id] { airplayNames[id] = name }
            enabledAirPlay.insert(id)
            turnOffNativeSpeaker(id, reason: off.reason, origin: .automatic)
            if off.reason == .needsCode { nativeAirPlay?.model.turnedOffAsking(off.id) }
        }
    }

    /// Makes the sender's speakers match the switches while streaming, and
    /// removes them all when streaming stops (`NativeAirPlayModel.plan`,
    /// `reconcilePlan` for a reconcile).
    func syncNativeSpeakers(reconcile: Bool = false) {
        guard let native = nativeAirPlay else { return }
        native.model.keepLetGo(enabled: enabledAirPlay)
        let plan = reconcile ? native.model.reconcilePlan(streaming: engine.isRunning, enabled: enabledAirPlay)
                             : native.model.plan(streaming: engine.isRunning, enabled: enabledAirPlay)
        guard !plan.isEmpty else { return }
        for id in plan.release {
            enabledAirPlay.remove(NativeAirPlayID.app(id))
            native.switchedOff(id)
            everyTimeGuard.switchedOff(NativeAirPlayID.app(id))
            DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(id)) switched off: it plays as part of its stereo pair or home theater group")
        }
        let released = Set(plan.release.map(NativeAirPlayID.app))
        airplayOrder.removeAll { released.contains($0) }   // their target's row stands for them now
        for id in plan.remove {
            // Its wait for the slot, or its reconnecting, ends.
            if native.model.clearsNoticeOnRemoval(id) { clearNotices([SpeakerKey.make(id: NativeAirPlayID.app(id), airplay: true)]) }
            native.remove(id)
            DebugTrace.log("[AudioSync] native AirPlay: removed \(nativeLabel(id))")
        }
        // The plan's own streaming input: stopEngine stops the engine before it syncs.
        let appeared = plan.changesRows ? adoptNativeRows(native.model, stopped: !engine.isRunning) : nil
        giveFirstRows(plan.add.map(NativeAirPlayID.app), airplay: true)
        for id in plan.add {
            let volume = NativeAirPlayModel.ownVolume(NativeAirPlayID.app(id), stored: airplayVolume)
            // It starts at the level its row shows, one its remote set included, as on Windows.
            native.add(id, volume: volume)
            let level = sendNativeRowLevel(NativeAirPlayID.app(id))
            DebugTrace.log("[AudioSync] native AirPlay: added \(nativeLabel(id)) at level \(Int(level.rounded(.down))), volume \(Int(volume.rounded())), master \(Int(systemMaster.position(for: nil).rounded()))")
        }
        retimeLocalOutputs()
        for off in plan.turnOff {
            turnOffNativeSpeaker(NativeAirPlayID.app(off.id), reason: off.reason, origin: .automatic)
        }
        turnOffAppearedAsking(appeared?.asking ?? [])
        autoConnect((appeared?.joinable ?? []).map { SpeakerKey.make(id: $0, airplay: true) })
    }

    /// The user's click on a native speaker: it is switched, and the
    /// sender's speakers follow (streaming starts if it was off). Switched
    /// on, it is a new attempt: one that asks for a PIN pairs, and one that
    /// asks for a password AudioSync doesn't have this run prompts for it;
    /// switched off, a pairing under way stops.
    func setNativeAirPlayEnabled(_ id: String, _ on: Bool, origin: StartOrigin = .user) {
        if on, refusedAsTargetMember(id, origin: origin) || refusedByHomeTheater(id, origin: origin)
            || refusedAsCantPlay(id, origin: origin) { return }
        if on { clearNotices([SpeakerKey.make(id: id, airplay: true)]) }   // a new attempt
        // The user's switch brings back a speaker the core let go (S482, S483).
        if let receiver = NativeAirPlayID.receiver(id) {
            nativeAirPlay?.model.letGo.remove(receiver)
            nativeAirPlay?.model.taken.remove(receiver)
            if !on { nativeAirPlay?.switchedOff(receiver) }
        }
        if on { enabledAirPlay.insert(id) } else { enabledAirPlay.remove(id) }
        if !on { endNativeAttempt(id) } else if let ids = origin.attemptsToBegin([id]) { beginNativeAttempts(ids) }
        if on, origin == .remote { everyTimeGuard.turnedOnByPhone([id]) }
        if StreamingPolicy.startsStreaming(turnedOn: on, streaming: engine.isRunning) {
            startEngine(origin: origin)
        } else {
            syncNativeSpeakers()
            stopIfIdle()
        }
        pushModel()
    }

    /// A member of a listed stereo pair or home theater group plays only as
    /// part of it (P176): switched on by itself it stays off, and says why.
    private func refusedAsTargetMember(_ id: String, origin: StartOrigin) -> Bool {
        guard let receiver = NativeAirPlayID.receiver(id), let native = nativeAirPlay,
              let target = native.model.holdingTarget(receiver, on: enabledAirPlay.contains(id)) else { return false }
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(receiver)) stays off: it plays as part of \(nativeLabel(target))")
        notify(text.nativeAirPlayPlaysInGroup(name: shownName(airPlay: id), group: shownName(airPlay: NativeAirPlayID.app(target))),
               origin: origin, subject: SpeakerKey.make(id: id, airplay: true),
               shortName: text.cantPlayNoticeName(shownName(airPlay: id)))
        pushModel()
        return true
    }

    /// A stereo pair or home theater group with no member that can play
    /// (P176): switched on, it stays off, and says why.
    func refusedAsCantPlay(_ id: String, origin: StartOrigin) -> Bool {
        guard let receiver = NativeAirPlayID.receiver(id), let model = nativeAirPlay?.model,
              model.targetCantPlay(receiver) != nil, let off = model.cantPlayTurnOff(receiver),
              let words = nativeTurnOffText(id, off.reason, onThisMac: false) else { return false }
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(receiver)) stays off: no member can play (\(off.reason))")
        notify(words, origin: origin, subject: SpeakerKey.make(id: id, airplay: true),
               shortName: text.cantPlayNoticeName(shownName(airPlay: id)))
        pushModel()
        return true
    }

    /// An Apple TV and its home theater group never play at once (P229):
    /// switched on while the other side is on, it stays off, and says why.
    func refusedByHomeTheater(_ id: String, origin: StartOrigin) -> Bool {
        guard let receiver = NativeAirPlayID.receiver(id),
              nativeAirPlay?.model.homeTheaterConflict(receiver, enabled: enabledAirPlay) == true else { return false }
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(receiver)) stays off: its home theater group and Apple TV can't play at once")
        if let words = nativeTurnOffText(id, .playsThroughSpeakers, onThisMac: false) {
            notify(words, origin: origin, subject: SpeakerKey.make(id: id, airplay: true),
                   shortName: text.cantPlayNoticeName(shownName(airPlay: id)))
        }
        pushModel()
        return true
    }

    /// Forget Pairing or Forget Password on a native speaker's row: its
    /// credentials go, AirPlay 2 ones included, and so does the password
    /// typed for it, so it asks for a PIN or password again; a speaker that
    /// is on goes off, as on Windows.
    func forgetNativePairing(_ id: String) {
        guard let receiver = NativeAirPlayID.receiver(id) else { return }
        endNativeAttempt(id)
        nativeAirPlay?.forgetPairing(receiver) { [weak self] saved in self?.pairingsWritten(saved) }
        nativeAirPlay?.setPassword(receiver, nil)
        nativeAirPlay?.model.forgetPassword(receiver)
        nativePasswords[receiver] = nil
        clearNotices(Notice.forgotten(airPlay: id))
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(receiver)) pairing and password forgotten")
        if enabledAirPlay.remove(id) != nil {
            nativeAirPlay?.switchedOff(receiver)
            syncNativeSpeakers()
            stopIfIdle()
        }
        pushModel()
    }

    /// A native speaker's row moved to `volume`, the speaker's own level
    /// (S290): it gets that level, and the own volume behind it is stored.
    /// With the zone at 0 nothing changes.
    func setNativeAirPlayVolume(_ id: String, _ volume: Double) {
        let zone = airPlayZoneVolume(id)
        if let moved = AirPlayDeviceLevel.move(row: volume, zone: zone) {
            airplayVolume[id] = moved.own
            airplayHeldLevel[id] = nil
            // A speaker Calibrate All Speakers keeps silent gets its volume back when the run ends.
            if let receiver = NativeAirPlayID.receiver(id), calibrateAllRun?.silences(airPlay: id) != true {
                nativeAirPlay?.setDeviceLevel(receiver, own: moved.own, level: moved.level)
            }
            // A drag, in the window or on the phone, gets one line once it rests (S348).
            let n = airPlayVolumeLog.step(id)
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
                guard let self, self.airPlayVolumeLog.isLast(id, n) else { return }
                DebugTrace.log("[AudioSync] volume of \(id) set to \(String(format: "%.2f", volume))")
            }
        }
        pushModel()
    }

    /// A preset gave AirPlay speaker `id` its own volume back: it plays at
    /// min(100, s × k) and its row shows that (S290).
    func setNativeAirPlayOwnVolume(_ id: String, _ own: Double) {
        airplayVolume[id] = own
        airplayHeldLevel[id] = nil
        if let receiver = NativeAirPlayID.receiver(id), calibrateAllRun?.silences(airPlay: id) != true {
            nativeAirPlay?.setVolume(receiver, volume: own)
        }
        pushModel()
    }

    /// A zone move keeps each own volume, so the AirPlay rows whose zone
    /// volume changed show min(100, s × k) again (S290).
    func forgetAirPlayHeldLevels(zonedFrom old: [SpeakerZone]) {
        for id in SpeakerZone.volumeChanged(old, zones, kind: .airplay) {
            airplayHeldLevel[id] = nil
        }
    }

    /// Sends AirPlay speaker `id` (app ID) the device level its row shows, as
    /// it joins or gets its volume back after Calibrate All Speakers; returns it.
    @discardableResult
    func sendNativeRowLevel(_ id: String, afterCalibration: Bool = false) -> Double {
        let own = NativeAirPlayModel.ownVolume(id, stored: airplayVolume)
        let (level, held) = AirPlayDeviceLevel.restored(own: own, zone: airPlayZoneVolume(id),
                                                        held: airplayHeldLevel[id], afterCalibration: afterCalibration)
        airplayHeldLevel[id] = held
        if let receiver = NativeAirPlayID.receiver(id) {
            nativeAirPlay?.setDeviceLevel(receiver, own: own, level: level)
        }
        return level
    }

    /// The zone volume of AirPlay speaker `id` (app ID), 100 in no zone (S249).
    func airPlayZoneVolume(_ id: String) -> Double {
        SpeakerZone.volumes(zones, kind: .airplay)[id] ?? SpeakerZone.noZoneVolume
    }

    /// The whole number AirPlay speaker `id`'s row shows (S290).
    func airPlayRowLevel(_ id: String) -> Double {
        AirPlayDeviceLevel.row(own: NativeAirPlayModel.ownVolume(id, stored: airplayVolume), zone: airPlayZoneVolume(id),
                               held: airplayHeldLevel[id])
    }

    /// A native speaker's slider drag began or ended: the core ignores read-backs during it.
    func setNativeAirPlayVolumeDragging(_ id: String, _ dragging: Bool) {
        if let receiver = NativeAirPlayID.receiver(id) {
            nativeAirPlay?.setVolumeDragging(receiver, dragging)
        }
    }

    /// A new capture started (P143): the speakers play on, on the same timeline.
    func nativeCaptureStarted() {
        nativeAirPlay?.captureStarted()
    }

    /// A native row went off: the core lets it go and drops its take-back.
    func nativeSwitchedOff(_ id: String) {
        if let receiver = NativeAirPlayID.receiver(id) { nativeAirPlay?.switchedOff(receiver) }
    }

    /// Switches a native speaker off and says why. Its attempt ends first,
    /// whether or not it is still switched on: a cancelled prompt leaves its
    /// stage in the model so that this stops the pairing that waited for it.
    func turnOffNativeSpeaker(_ id: String, reason: NativeTurnOff, origin: StartOrigin) {
        let onThisMac = everyTimeGuard.byPhone.contains(id)
        let reason = everyTimeGuard.turnedOff(id, reason: reason)
        endNativeAttempt(id)
        guard enabledAirPlay.contains(id) else { return }
        DebugTrace.log("[AudioSync] native AirPlay: \(nativeLabel(NativeAirPlayID.receiver(id) ?? id)) turned off (\(reason))")
        enabledAirPlay.remove(id)
        nativeSwitchedOff(id)
        if let words = nativeTurnOffText(id, reason, onThisMac: onThisMac) {
            notify(words, origin: origin, subject: SpeakerKey.make(id: id, airplay: true),
                   shortName: text.cantPlayNoticeName(shownName(airPlay: id)))
        }
        let timing = reason == .timingUnavailable
        updatePtpPortNotice { $0.turnedOff(id, timing: timing) }
        syncNativeSpeakers()
        stopIfIdle()
        pushModel()
    }

    /// Nil for the user's own Cancel, which says nothing (S223).
    private func nativeTurnOffText(_ id: String, _ reason: NativeTurnOff, onThisMac: Bool) -> String? {
        let name = shownName(airPlay: id)
        let unasked = NativeAirPlayID.receiver(id).map { nativeAirPlay?.model.refusedUnasked($0) == true } ?? false
        switch reason {
        case .needsCode, .needsPassword:
            guard let words = text.nativeAirPlayAsksForCode(name: name, reason: reason, unasked: unasked,
                                                            onThisMac: onThisMac) else {
                assertionFailure("no PIN or password notice for \(reason)")
                return text.nativeAirPlayNotAccepted(name: name)
            }
            return words
        case .unreachable: return text.airPlayTurnedOff(name: name, reason: .unreachable)
        case .busy: return text.nativeAirPlayBusy(name: name)
        case .refused: return text.nativeAirPlayRefused(name: name)
        case .cantPlay: return text.nativeAirPlayCantPlay(name: name)
        case .needsAirPlay2: return text.nativeAirPlayNeedsAirPlay2(name: name)
        case .timingUnavailable: return text.nativeAirPlayTimingUnavailable(name: name)
        case .receiverUnverified: return text.nativeAirPlayReceiverUnverified(name: name)
        case .playsThroughSpeakers:
            return NativeAirPlayID.receiver(id).flatMap(NativeTarget.kind) == nil
                ? text.nativeAirPlayPlaysThroughSpeakers(name: name)
                : text.nativeAirPlayAppleTVPlays(name: name)
        case .memberNeedsPassword(let member):
            let memberID = NativeAirPlayID.app(member)
            let memberName = speakerNames.renamed(key: SpeakerKey.make(id: memberID, airplay: true))
                ?? nativeAirPlay?.model.names[member] ?? member
            return text.nativeAirPlayMemberNeedsPassword(member: memberName, target: name)
        case .cancelled: return nil
        case .pairingFailed: return text.nativeAirPlayPairingFailed(name: name)
        case .codeRefused: return text.nativeAirPlayCodeRefused(name: name)
        case .stillNeedsCode: return text.airPlayTurnedOff(name: name, reason: .stillNeedsCode)
        }
    }

    /// A receiver for the debug log: its name and ID.
    private func nativeLabel(_ receiver: String) -> String {
        nativeAirPlay?.model.names[receiver].map { "\($0) (\(receiver))" } ?? receiver
    }
}
