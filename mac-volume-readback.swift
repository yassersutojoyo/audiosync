// Measures how soon a Mac output shows a volume that was written to it.
//
//   swift mac-volume-readback.swift
//
// Quit AudioSync first, since it follows the Mac's volume, and leave the volume alone for the few
// seconds this takes. Each output goes one step down and back up 50 times, never above where it was,
// and ends where it was, also after Ctrl-C. Nothing plays, and no mute or default output changes.
// Written from Apple's Core Audio headers alone.

import CoreAudio
import Foundation

enum Stop {
    static var asked: sig_atomic_t = 0
}

let rounds = 50
/// A sixteenth, as one press of a volume key.
let step: Float32 = 1.0 / 16
/// How long a written level may take to show, in milliseconds.
let limit = 2000.0

func address(_ selector: AudioObjectPropertySelector, _ scope: AudioObjectPropertyScope,
             _ element: AudioObjectPropertyElement) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: element)
}

func number(_ device: AudioObjectID, _ selector: AudioObjectPropertySelector) -> UInt32? {
    var property = address(selector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain)
    var value: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    return AudioObjectGetPropertyData(device, &property, 0, nil, &size, &value) == noErr ? value : nil
}

func milliseconds(since start: UInt64) -> Double {
    Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6
}

struct Output {
    let device: AudioObjectID
    /// Every volume that can be set: 0 is the whole output's, 1 and 2 its channels'.
    let elements: [AudioObjectPropertyElement]
    let found: [Float32]

    init?(_ device: AudioObjectID) {
        let settable = [AudioObjectPropertyElement]([0, 1, 2]).filter { Output.isSettable(device, $0) }
        let levels = settable.compactMap { Output.level(device, $0) }
        guard !levels.isEmpty, levels.count == settable.count else { return nil }
        self.device = device
        elements = settable
        found = levels
    }

    /// The whole output's volume where it has one, else each channel's.
    var written: Range<Int> { elements[0] == 0 ? 0..<1 : 0..<elements.count }
    var lower: [Float32] { found.map { $0 > step ? $0 - step : $0 } }

    var transport: String {
        switch number(device, kAudioDevicePropertyTransportType) {
        case kAudioDeviceTransportTypeBuiltIn: return "built-in"
        case kAudioDeviceTransportTypeUSB: return "USB"
        case kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE: return "Bluetooth"
        default: return "other"
        }
    }

    /// An output that doesn't say whether something plays there counts as in use.
    var isInUse: Bool { number(device, kAudioDevicePropertyDeviceIsRunningSomewhere) != 0 }

    static func isSettable(_ device: AudioObjectID, _ element: AudioObjectPropertyElement) -> Bool {
        var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, element)
        var settable: DarwinBoolean = false
        return AudioObjectHasProperty(device, &property)
            && AudioObjectIsPropertySettable(device, &property, &settable) == noErr && settable.boolValue
    }

    static func level(_ device: AudioObjectID, _ element: AudioObjectPropertyElement) -> Float32? {
        var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, element)
        var value: Float32 = 0
        var size = UInt32(MemoryLayout<Float32>.size)
        return AudioObjectGetPropertyData(device, &property, 0, nil, &size, &value) == noErr ? value : nil
    }

    func write(_ level: Float32, at index: Int) -> Bool {
        var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, elements[index])
        var value = min(level, found[index])
        let size = UInt32(MemoryLayout<Float32>.size)
        return AudioObjectSetPropertyData(device, &property, 0, nil, size, &value) == noErr
    }

    func write(_ levels: [Float32]) -> Bool {
        written.map { write(levels[$0], at: $0) }.allSatisfy { $0 }
    }

    /// Whether every volume is nearer to `levels` than to `others`.
    func shows(_ levels: [Float32], not others: [Float32]) -> Bool {
        written.allSatisfy { index in
            guard levels[index] != others[index] else { return true }
            guard let now = Output.level(device, elements[index]) else { return false }
            return abs(now - levels[index]) < abs(now - others[index])
        }
    }

    /// The milliseconds until `levels` show and whether the first read had them; nil past the limit.
    func wait(for levels: [Float32], not others: [Float32]) -> (delay: Double, atOnce: Bool)? {
        let start = DispatchTime.now().uptimeNanoseconds
        var isFirst = true
        while true {
            let isShown = shows(levels, not: others)
            let delay = milliseconds(since: start)
            if isShown { return (delay, isFirst) }
            if delay > limit || Stop.asked != 0 { return nil }
            isFirst = false
            usleep(100)
        }
    }

    var isAsFound: Bool {
        elements.indices.allSatisfy { index in
            guard let now = Output.level(device, elements[index]) else { return false }
            return abs(now - found[index]) < 0.0005
        }
    }

    /// Writes even when the level looks right: a lower one may still be on its way.
    func restore() -> Bool {
        _ = write(found)
        for _ in 0..<3 {
            let start = DispatchTime.now().uptimeNanoseconds
            while !isAsFound, milliseconds(since: start) < limit { usleep(1000) }
            if isAsFound { return true }
            for index in elements.indices { _ = write(found[index], at: index) }
        }
        return isAsFound
    }

    func text(_ levels: [Float32?]) -> String {
        written.map { index in levels[index].map { String(format: "%.4f", $0) } ?? "gone" }.joined(separator: "/")
    }
}

/// Prints one line; false when the volume isn't back where it was.
func measure(_ output: Output) -> Bool {
    let name = output.transport
    guard !output.isInUse else {
        print("\(name): not measured, something is playing on it")
        return true
    }
    guard output.written.contains(where: { output.lower[$0] < output.found[$0] }) else {
        print("\(name): not measured, its volume is too low to go one step lower")
        return true
    }
    var writes = 0
    var atOnce = 0
    var longest = 0.0
    var ending = ""
    while writes < rounds, ending.isEmpty {
        if Stop.asked != 0 {
            ending = ", stopped by you"
        } else if output.isInUse {
            ending = ", stopped because something started playing on it"
        } else if !output.write(output.lower) {
            ending = ", stopped because macOS refused a write"
        } else {
            writes += 1
            if let shown = output.wait(for: output.lower, not: output.found) {
                atOnce += shown.atOnce ? 1 : 0
                longest = max(longest, shown.delay)
                if !output.write(output.found) || output.wait(for: output.found, not: output.lower) == nil {
                    ending = Stop.asked != 0 ? ", stopped by you" : ", stopped because the way back didn't show within 2 s"
                }
            } else {
                ending = Stop.asked != 0 ? ", stopped by you" : ", stopped because the last write didn't show within 2 s"
            }
        }
    }
    let isBack = output.restore()
    let after = output.elements.map { Output.level(output.device, $0) }
    print("\(name): \(atOnce) of \(writes) writes shown at once, longest delay \(String(format: "%.2f", longest)) ms, "
        + "level \(output.text(output.found)) before and \(output.text(after)) after"
        + ending + (isBack ? "" : ", NOT put back"))
    return isBack
}

Stop.asked = 0
for one in [SIGINT, SIGTERM, SIGHUP, SIGQUIT] { signal(one) { _ in Stop.asked = 1 } }
// Neither a closed pipe nor Ctrl-Z may leave a volume one step down.
for one in [SIGPIPE, SIGTSTP] { signal(one, SIG_IGN) }

var list = address(kAudioHardwarePropertyDevices, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain)
var bytes: UInt32 = 0
let system = AudioObjectID(kAudioObjectSystemObject)
var devices: [AudioObjectID] = []
if AudioObjectGetPropertyDataSize(system, &list, 0, nil, &bytes) == noErr, bytes > 0 {
    devices = [AudioObjectID](repeating: 0, count: Int(bytes) / MemoryLayout<AudioObjectID>.size)
    if AudioObjectGetPropertyData(system, &list, 0, nil, &bytes, &devices) != noErr { devices = [] }
}
let outputs = devices.compactMap { Output($0) }
if outputs.isEmpty { print("No output here has a volume that can be set.") }
var isAllBack = true
for output in outputs where Stop.asked == 0 { isAllBack = measure(output) && isAllBack }
print("Not covered: an output that is unplugged right after a write, and whether macOS keeps the new volume then. "
    + "That takes pulling the cable.")
exit(!isAllBack ? 1 : Stop.asked != 0 ? 130 : 0)
