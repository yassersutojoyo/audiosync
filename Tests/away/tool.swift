import CoreAudio
import Foundation

// tool outputs | tool try-volume | tool default <uid> | tool hog <uid> | tool meter <uid>
// `meter` prints, four times a second, the peak a loopback device's input
// carries (what the computer plays there) and the device's volume.

func address(_ selector: AudioObjectPropertySelector,
             _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain)
}

func devices() -> [AudioObjectID] {
    var wanted = address(kAudioHardwarePropertyDevices)
    var size: UInt32 = 0
    let system = AudioObjectID(kAudioObjectSystemObject)
    guard AudioObjectGetPropertyDataSize(system, &wanted, 0, nil, &size) == noErr, size > 0 else { return [] }
    var ids = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
    guard AudioObjectGetPropertyData(system, &wanted, 0, nil, &size, &ids) == noErr else { return [] }
    return ids
}

func text(_ id: AudioObjectID, _ selector: AudioObjectPropertySelector) -> String {
    var wanted = address(selector)
    var held: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(id, &wanted, 0, nil, &size, &held) == noErr else { return "" }
    return held.map { $0.takeRetainedValue() as String } ?? ""
}

func streams(_ id: AudioObjectID, _ scope: AudioObjectPropertyScope) -> Int {
    var wanted = address(kAudioDevicePropertyStreams, scope)
    var size: UInt32 = 0
    return AudioObjectGetPropertyDataSize(id, &wanted, 0, nil, &size) == noErr ? Int(size) / 4 : 0
}

func volume(_ id: AudioObjectID) -> String {
    var wanted = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput)
    var level: Float32 = 0
    var size = UInt32(MemoryLayout<Float32>.size)
    guard AudioObjectGetPropertyData(id, &wanted, 0, nil, &size, &level) == noErr else { return "none" }
    return String(format: "%.2f", level)
}

/// Sets the output volume of `id` through Core Audio, reads it back and puts the old one back.
func tryVolume(_ id: AudioObjectID) -> String {
    var wanted = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput)
    guard AudioObjectHasProperty(id, &wanted) else { return "no volume on the main element" }
    var settable = DarwinBoolean(false)
    AudioObjectIsPropertySettable(id, &wanted, &settable)
    let size = UInt32(MemoryLayout<Float32>.size)
    var old: Float32 = 0
    var read = size
    guard AudioObjectGetPropertyData(id, &wanted, 0, nil, &read, &old) == noErr else { return "volume not readable" }
    var other: Float32 = old > 0.5 ? 0.25 : 0.75
    let status = AudioObjectSetPropertyData(id, &wanted, 0, nil, size, &other)
    usleep(300_000)
    let after = volume(id)
    AudioObjectSetPropertyData(id, &wanted, 0, nil, size, &old)
    usleep(300_000)
    return "settable \(settable.boolValue), was \(old), asked for \(other), status \(status), reads \(after), "
        + "put back to \(volume(id))"
}

setvbuf(stdout, nil, _IOLBF, 0)
let arguments = CommandLine.arguments
let command = arguments.count > 1 ? arguments[1] : ""
if command == "outputs" {
    for id in devices() where streams(id, kAudioObjectPropertyScopeOutput) > 0 {
        let name = text(id, kAudioObjectPropertyName)
        let inputs = streams(id, kAudioObjectPropertyScopeInput)
        print("\(text(id, kAudioDevicePropertyDeviceUID))\t\(name)\tinput streams \(inputs)\tvolume \(volume(id))")
    }
    exit(0)
}
if command == "try-volume" {
    for id in devices() where streams(id, kAudioObjectPropertyScopeOutput) > 0 {
        print("\(text(id, kAudioObjectPropertyName)): \(tryVolume(id))")
    }
    exit(0)
}
guard arguments.count > 2,
      var device = devices().first(where: { text($0, kAudioDevicePropertyDeviceUID) == arguments[2] }) else {
    print("no such device")
    exit(1)
}
switch command {
case "default":
    var wanted = address(kAudioHardwarePropertyDefaultOutputDevice)
    let status = AudioObjectSetPropertyData(AudioObjectID(kAudioObjectSystemObject), &wanted, 0, nil,
                                            UInt32(MemoryLayout<AudioObjectID>.size), &device)
    print("default output set, status \(status)")
case "hog":
    var wanted = address(kAudioDevicePropertyHogMode)
    var owner = getpid()
    var size = UInt32(MemoryLayout<pid_t>.size)
    let status = AudioObjectSetPropertyData(device, &wanted, 0, nil, size, &owner)
    var holder: pid_t = -1
    AudioObjectGetPropertyData(device, &wanted, 0, nil, &size, &holder)
    print("hog status \(status), holder \(holder), own process \(getpid())")
    sleep(600)
case "meter":
    let peak = UnsafeMutablePointer<Float>.allocate(capacity: 1)
    peak.initialize(to: 0)
    var proc: AudioDeviceIOProcID?
    let made = AudioDeviceCreateIOProcIDWithBlock(&proc, device, nil) { _, input, _, _, _ in
        for buffer in UnsafeMutableAudioBufferListPointer(UnsafeMutablePointer(mutating: input)) {
            guard let samples = buffer.mData?.assumingMemoryBound(to: Float.self) else { continue }
            for index in 0..<Int(buffer.mDataByteSize) / 4 { peak.pointee = max(peak.pointee, abs(samples[index])) }
        }
    }
    let started = AudioDeviceStart(device, proc)
    print("meter: created \(made), started \(started)")
    var last = ""
    var lastAt = 0.0
    while true {
        usleep(50_000)
        let level = peak.pointee
        peak.pointee = 0
        let now = Date().timeIntervalSince1970
        let state = (level > 0.0005 ? "HEARD at \(String(format: "%.1f", level))" : "SILENT") + ", volume \(volume(device))"
        if state != last || now - lastAt >= 10 {
            print(String(format: "METER %.3f  ", now) + state)
            last = state
            lastAt = now
        }
    }
default:
    print("unknown command")
}
