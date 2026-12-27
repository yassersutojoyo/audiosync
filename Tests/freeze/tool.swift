import CoreAudio
import CoreGraphics
import Foundation

// tool outputs | tool windows | tool default <uid> | tool hog <uid>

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
if command == "windows" {
    // Owner and size only: a permission question shows as a window of macOS's own.
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    for window in list {
        let bounds = window[kCGWindowBounds as String] as? [String: Any] ?? [:]
        print("\(window[kCGWindowOwnerName as String] ?? "?"), layer \(window[kCGWindowLayer as String] ?? "?"), "
              + "\(bounds["Width"] ?? "?")x\(bounds["Height"] ?? "?")")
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
default:
    print("unknown command")
}
