// Times how long a volume write takes to read back on this machine's own outputs.
import CoreAudio
import Foundation

func address(_ selector: AudioObjectPropertySelector, _ scope: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal,
             _ element: AudioObjectPropertyElement = kAudioObjectPropertyElementMain) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: selector, mScope: scope, mElement: element)
}

func number(_ id: AudioObjectID, _ selector: AudioObjectPropertySelector) -> UInt32 {
    var property = address(selector)
    var value: UInt32 = 0
    var size = UInt32(MemoryLayout<UInt32>.size)
    return AudioObjectGetPropertyData(id, &property, 0, nil, &size, &value) == noErr ? value : 0
}

func name(_ id: AudioObjectID) -> String {
    var property = address(kAudioObjectPropertyName)
    var value: Unmanaged<CFString>?
    var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
    guard AudioObjectGetPropertyData(id, &property, 0, nil, &size, &value) == noErr, let value else { return "?" }
    return value.takeRetainedValue() as String
}

func volume(_ id: AudioObjectID, _ element: AudioObjectPropertyElement) -> Float32? {
    var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, element)
    var value: Float32 = 0
    var size = UInt32(MemoryLayout<Float32>.size)
    return AudioObjectGetPropertyData(id, &property, 0, nil, &size, &value) == noErr ? value : nil
}

func write(_ id: AudioObjectID, _ element: AudioObjectPropertyElement, _ level: Float32) -> OSStatus {
    var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, element)
    var value = level
    return AudioObjectSetPropertyData(id, &property, 0, nil, UInt32(MemoryLayout<Float32>.size), &value)
}

var property = address(kAudioHardwarePropertyDevices)
var size: UInt32 = 0
AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &property, 0, nil, &size)
var devices = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &property, 0, nil, &size, &devices)
print("devices: \(devices.count), default output: \(number(AudioObjectID(kAudioObjectSystemObject), kAudioHardwarePropertyDefaultOutputDevice))")

for device in devices {
    let transport = number(device, kAudioDevicePropertyTransportType)
    let letters = String(bytes: [24, 16, 8, 0].map { UInt8((transport >> $0) & 255) }, encoding: .ascii) ?? "?"
    let element = [UInt32(0), 1].first { element in
        var property = address(kAudioDevicePropertyVolumeScalar, kAudioObjectPropertyScopeOutput, element)
        var settable: DarwinBoolean = false
        return AudioObjectHasProperty(device, &property)
            && AudioObjectIsPropertySettable(device, &property, &settable) == noErr && settable.boolValue
    }
    print("device \(device) \(name(device)), transport \(letters), settable output volume: \(element.map { "element \($0)" } ?? "none")")
    guard let element, let found = volume(device, element) else { continue }
    var stale = 0, never = 0
    var slowest = 0.0
    for round in 0..<200 {
        let before = volume(device, element) ?? -1
        let level: Float32 = round % 2 == 0 ? 0.25 : 0.75
        let start = DispatchTime.now().uptimeNanoseconds
        let status = write(device, element, level)
        var now = volume(device, element) ?? -1
        if status != noErr { print("write failed: \(status)"); break }
        if now == before { stale += 1 }
        while abs(now - level) > 0.04, DispatchTime.now().uptimeNanoseconds - start < 1_000_000_000 {
            usleep(100)
            now = volume(device, element) ?? -1
        }
        if abs(now - level) > 0.04 { never += 1 }
        slowest = max(slowest, Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
    }
    _ = write(device, element, found)
    print("200 writes: \(stale) still read the old volume right after the call, \(never) not within 1 s, slowest \(String(format: "%.2f", slowest)) ms")
}
