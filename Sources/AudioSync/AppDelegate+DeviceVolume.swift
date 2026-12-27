import CoreAudio
import Foundation

// The output devices' own volume and mute (DeviceVolume.swift, S192 to S202):
// which outputs are followed, and the one-click fix.

extension AppDelegate {

    /// The follower on Core Audio; a change it reports reaches the views at once.
    func makeDeviceVolumes() -> DeviceVolumes {
        let volumes = DeviceVolumes(access: CoreAudioDeviceVolumeAccess())
        volumes.onChange = { [weak self] in self?.publishDeviceVolumes() }
        volumes.onLevel = { [weak self] uid, level in
            guard let self else { return }
            let before = self.localVolumeMemory
            self.localVolumeMemory.reported(uid, level: level)
            if self.localVolumeMemory != before { self.saveLocalVolumes() }
            if uid == self.localReference { self.publishBuiltInVolume() }
        }
        return volumes
    }

    /// Follows the own volume of every listed local output that is switched
    /// on, whether or not a session runs, and of no other device (S192,
    /// S195); returns what their rows show. Called with every model push,
    /// which follows each switch-on, switch-off and device list change;
    /// it reads only outputs newly followed and never writes.
    func followDeviceVolumes() -> [String: DeviceVolumeHint] {
        let listed = localOrder.compactMap { localDevices[$0] }
        deviceVolumes.follow(DeviceVolumes.wanted(enabled: enabledLocal, listed: listed))
        followLocalVolumes(listing: listed)
        return shownVolumeHints
    }

    /// The fix the user clicked under local output `uid` (S197).
    func fixDeviceVolume(_ uid: String) {
        deviceVolumes.fix(uid)
    }

    // MARK: The remembered macOS volume (LocalVolumeMemory)

    /// The macOS volume of local output `uid`'s own device, 0 to 1; nil when
    /// it isn't listed or has no settable volume, so no slider shows for it.
    func systemVolume(_ uid: String) -> Double? {
        localDevices[uid].flatMap { deviceVolumes.level($0.id) }
    }

    /// Local output `uid`'s device is muted in macOS.
    func systemMuted(_ uid: String) -> Bool {
        localDevices[uid].map { deviceVolumes.muted($0.id) } ?? false
    }

    /// The user set that volume on the output's slider: it is written to the
    /// device, unmuting it, and becomes the remembered level, stored when
    /// `save` (a drag saves once, on release). False when the device refused it.
    @discardableResult
    func setSystemVolume(_ uid: String, _ level: Double, save: Bool = true) -> Bool {
        let level = min(1, max(0, level))
        guard let device = localDevices[uid] else { return false }
        guard deviceVolumes.setLevelUnmuting(device.id, level) else { return false }
        // The default output's level is the master's, never set again at a start (S494).
        if uid != systemMaster.systemOutputUID {
            localVolumeMemory.chosen(uid, level: level, reads: deviceVolumes.level(device.id))
        }
        if save { saveLocalVolumes() }
        return true
    }

    /// Gives each local output that starts playing its remembered macOS level
    /// before its first audio, and each one that stopped the level it was
    /// found at once its fade-out is over. Called before every local-output
    /// sync and with every model push.
    func followLocalVolumes(listing: [AudioDevices.Device]) {
        var outputs = playingLocalVolumes(listing)
        let waiting = LocalVolumeMemory.waiting(Set(outputs.keys), original: systemMaster.output?.uids ?? [],
                                                silenced: systemMaster.silencing)
        for uid in waiting { outputs[uid] = nil }
        putBackLocalVolumes(waiting)
        let before = localVolumeMemory
        if let uid = systemMaster.systemOutputUID { localVolumeMemory.released(uid) }
        for uid in localVolumeMemory.unsettled where !localOrder.contains(uid) { localVolumeMemory.stopping(uid, reads: nil) }
        for (uid, device) in outputs.sorted(by: { $0.key < $1.key }) where !localVolumeMemory.playing.contains(uid) {
            guard let level = localVolumeMemory.switchedOn(uid, current: deviceVolumes.level(device)) else { continue }
            if deviceVolumes.setLevel(device, level) {
                DebugTrace.log("[AudioSync] output \(uid) macOS volume set to its remembered \(Int((level * 100).rounded()))%")
            } else {
                localVolumeMemory.refused(uid)
                DebugTrace.log("[AudioSync] output \(uid) refused its remembered macOS volume; left as it is")
            }
        }
        if localVolumeMemory != before { saveLocalVolumes() }
        // An unplugged one is let go once, so its level is read anew when it is back; no later push reschedules it.
        let stopped = localVolumeMemory.unsettled.subtracting(outputs.keys)
            .filter { localOrder.contains($0) || localVolumeMemory.playing.contains($0) }
        guard !stopped.isEmpty else { return }
        localVolumesStopping(stopped)
        DispatchQueue.main.asyncAfter(deadline: .now() + LocalVolumeMemory.putBackAfterS) { [weak self] in
            guard let self else { return }
            let still = self.playingLocalVolumes(self.localOrder.compactMap { self.localDevices[$0] })
            self.putBackLocalVolumes(stopped.subtracting(still.keys))
        }
    }

    /// The listed ones of `uids` are asked to stop, before their fade-out.
    func localVolumesStopping(_ uids: Set<String>) {
        let before = localVolumeMemory
        for uid in uids where localOrder.contains(uid) { localVolumeMemory.stopping(uid, reads: systemVolume(uid)) }
        if localVolumeMemory != before { saveLocalVolumes() }
    }

    /// Puts back the found macOS level of each of `uids` that is listed; an
    /// unlisted one keeps it stored, for when it is listed again or the next launch.
    func putBackLocalVolumes(_ uids: Set<String>) {
        let before = localVolumeMemory
        for uid in uids.sorted() {
            guard localOrder.contains(uid), let device = localDevices[uid] else {
                _ = localVolumeMemory.putBack(uid, reads: nil)
                continue
            }
            guard let level = localVolumeMemory.putBack(uid, reads: deviceVolumes.level(device.id)) else { continue }
            let done = deviceVolumes.setLevel(device.id, level)
            DebugTrace.log("[AudioSync] output \(uid) macOS volume put back to \(Int((level * 100).rounded()))%"
                + (done ? "" : ": refused"))
        }
        if localVolumeMemory != before { saveLocalVolumes() }
    }

    /// At launch, before anything plays: the found levels a crash left
    /// unrestored go back on the outputs listed now.
    func recoverLocalVolumes() {
        let listing = devices.allOutputDevices()
        let before = localVolumeMemory
        if let uid = systemMaster.systemOutputUID { localVolumeMemory.released(uid) }
        let current = listing.reduce(into: [String: Double]()) { $0[$1.uid] = deviceVolumes.level($1.id) }
        let back = localVolumeMemory.recover(current: current)
        guard localVolumeMemory != before else { return }
        for (uid, level) in back.sorted(by: { $0.key < $1.key }) {
            guard let device = listing.first(where: { $0.uid == uid }) else { continue }
            deviceVolumes.setLevel(device.id, level)
            DebugTrace.log("[AudioSync] output \(uid) macOS volume put back to \(Int((level * 100).rounded()))% "
                + "after an unclean quit")
        }
        saveLocalVolumes()
    }

    /// The local outputs that play through AudioSync, or are about to: those
    /// a sync attaches, listed, while a session runs. Not the default output
    /// while its volume is the master (S494).
    private func playingLocalVolumes(_ listing: [AudioDevices.Device]) -> [String: AudioDeviceID] {
        guard engine.isRunning else { return [:] }
        let attached = attachableLocal(nowS: ProcessInfo.processInfo.systemUptime)
        return DeviceVolumes.wanted(enabled: attached.filter { $0 != systemMaster.systemOutputUID }, listed: listing)
    }

    func saveLocalVolumes() {
        store.save(levels: localVolumeMemory.remembered, forKey: AppSettings.Keys.systemVolumesRemembered)
        store.save(levels: localVolumeMemory.found, forKey: AppSettings.Keys.systemVolumesFound)
        store.save(levels: localVolumeMemory.left, forKey: AppSettings.Keys.systemVolumesLeft)
    }

    /// The master shows the volume and mute of the output it drives, so that row has no hint of its own.
    private var shownVolumeHints: [String: DeviceVolumeHint] {
        deviceVolumes.hints.filter { $0.key != systemMaster.systemOutputUID }
    }

    private func publishDeviceVolumes() {
        let hints = shownVolumeHints
        if appModel.deviceVolumes != hints { appModel.deviceVolumes = hints }
        followCalibrateVolume()
    }
}
