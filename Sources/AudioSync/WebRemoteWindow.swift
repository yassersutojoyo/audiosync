import AppKit
import CAudioSyncCore
import CoreImage
import CoreImage.CIFilterBuiltins
import SwiftUI

/// The Web Remote setting, in a window of its own like the equalizer.
final class WebRemoteWindowController {
    private var window: NSWindow?
    private let remote: WebRemote
    private let text: UIStrings
    private let announcer = WebRemoteAnnouncer()

    init(remote: WebRemote, text: UIStrings) {
        self.remote = remote
        self.text = text
    }

    func show() {
        let opening = RemoteWindowShow.opens(visible: window?.isVisible)
        if window == nil {
            let view = WebRemoteView(settings: remote.settings, text: text, announcer: announcer)
            let host = NSHostingController(rootView: view)
            let panel = WebRemotePanel(contentViewController: host)
            panel.title = text.webRemoteTitle
            panel.styleMask = [.titled, .closable]
            panel.isReleasedWhenClosed = false
            panel.center()
            window = panel
            announcer.window = panel
        }
        if opening {
            remote.windowOpened()
            announcer.openedCode = remote.settings.code
        }
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }
}

/// Escape closes the Web Remote window, as it does the equalizer.
private final class WebRemotePanel: NSWindow {
    override func cancelOperation(_ sender: Any?) {
        performClose(sender)
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        closeOnEscape(event) || super.performKeyEquivalent(with: event)
    }
}

/// Reads the window's problems and pairing code to VoiceOver, only while the window is in front
/// of the user: the remote polls every second, also with the window closed.
final class WebRemoteAnnouncer {
    weak var window: NSWindow?
    /// The code made by opening the window; VoiceOver is already reading the window then.
    var openedCode: String?

    func say(_ line: String) {
        guard NSApp.isActive, window?.isVisible == true else { return }
        AccessibilityNotification.Announcement(line).post()
    }
}

/// The web remote's port field while it is being typed.
final class PortDraft: ObservableObject {
    @Published var text = ""
}

enum WebRemotePhone: Hashable {
    case iPhone, android
}

/// Which phone the setup steps are written for.
final class PhoneChoice: ObservableObject {
    @Published var phone = WebRemotePhone.iPhone
}

struct WebRemoteView: View {
    @ObservedObject var settings: WebRemoteSettings
    let text: UIStrings
    let announcer: WebRemoteAnnouncer
    /// The port as typed. An object rather than @State: the Command Line Tools
    /// toolchain ships without SwiftUI's macro plugins.
    @StateObject private var port = PortDraft()
    @StateObject private var phone = PhoneChoice()
    @FocusState private var portFocused: Bool

    var body: some View {
        let t = text
        VStack(alignment: .leading, spacing: 14) {
            Toggle(t.webRemoteTitle, isOn: Binding(get: { settings.enabled }, set: { settings.actions.setEnabled($0) }))
                .toggleStyle(.switch)
                .font(.headline)
                .layarKey(t.webRemoteTitle)
            Text(t.webRemoteSummary)
                .foregroundStyle(Brand.secondaryText)
                .fixedSize(horizontal: false, vertical: true)
                .layarKey(t.webRemoteSummary)
            let rows = RemoteWindowRows(enabled: settings.enabled, listening: isRunning)
            if rows.address, case .running(let port) = settings.status {
                Divider()
                addressSection(port: port, t)
                Divider()
                codeSection(t)
            }
            if rows.port {
                if case .failed(let error, let port) = settings.status {
                    Label(failure(error, port: port, t), systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(Brand.errorText)
                        .fixedSize(horizontal: false, vertical: true)
                        .layarKey(failure(error, port: port, t))
                }
                Divider()
                portSection(t)
            }
            // A lost phone can be unpaired before the remote is turned on again.
            if isRunning || settings.deviceCount > 0 || settings.forgetFailed {
                Divider()
                devicesSection(t)
            }
            Text(t.webRemotePlainHTTP)
                .font(.caption)
                .foregroundStyle(Brand.secondaryText)
                .fixedSize(horizontal: false, vertical: true)
                .layarKey(t.webRemotePlainHTTP)
        }
        .padding(20)
        .frame(width: 460, alignment: .leading)
        .tint(Brand.teal)
        .onAppear { port.text = String(settings.port) }
        .onChange(of: settings.port) { _, newPort in port.text = String(newPort) }
        .onChange(of: settings.status) { _, now in
            if case .failed(let error, let port) = now { announcer.say(failure(error, port: port, t)) }
        }
        .onChange(of: settings.locked) { _, now in
            if now { announcer.say(t.webRemoteLocked) }
        }
        // Stopping the remote clears the code; only a running, unlocked remote shows it.
        .onChange(of: settings.code) { _, now in
            defer { announcer.openedCode = nil }
            guard isRunning, !settings.locked, now == nil || now != announcer.openedCode else { return }
            announcer.say(now.map { t.webRemoteCodeLabel($0) } ?? t.webRemoteCodeExpired)
        }
        .onChange(of: RemotePort.parse(port.text) == nil) { _, outOfRange in
            if outOfRange && settings.enabled { announcer.say(t.webRemotePortRange) }
        }
    }

    private var isRunning: Bool {
        if case .running = settings.status { return true }
        return false
    }

    private func failure(_ error: Int32, port: Int, _ t: UIStrings) -> String {
        switch error {
        case ASC_REMOTE_ERROR_PORT_IN_USE: return t.webRemotePortInUse(port)
        case ASC_REMOTE_ERROR_LISTEN: return t.webRemoteListenFailed(port)
        default: return t.webRemoteStartFailed
        }
    }

    // MARK: Sections

    @ViewBuilder
    private func addressSection(port: Int, _ t: UIStrings) -> some View {
        let urls = settings.addresses.urls(port: port)
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .top, spacing: 16) {
                if let first = urls.first, let qr = QRCodeImage.make(first) {
                    Image(nsImage: qr)
                        .interpolation(.none)
                        .resizable()
                        .frame(width: 132, height: 132)
                        // Dark modules on white in both appearances: cameras need that contrast.
                        .padding(8)
                        .background(RoundedRectangle(cornerRadius: 8).fill(Color.white))
                        .accessibilityLabel(t.webRemoteQRLabel(first))
                        .layarKey(t.webRemoteQRLabel(first))
                }
                VStack(alignment: .leading, spacing: 6) {
                    Text(t.webRemoteAddressTitle)
                        .font(.subheadline.weight(.semibold))
                        .accessibilityAddTraits(.isHeader)
                        .layarKey(t.webRemoteAddressTitle)
                    if urls.isEmpty {
                        Text(t.webRemoteNoAddress).foregroundStyle(Brand.errorText)
                    }
                    ForEach(Array(urls.enumerated()), id: \.offset) { index, url in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(index == 0 ? t.webRemoteAddressLabel : t.webRemoteIPLabel)
                                .font(.caption)
                                .foregroundStyle(Brand.secondaryText)
                            Text(url)
                                .font(index == 0 ? .body.monospaced() : .callout.monospaced())
                                .foregroundStyle(index == 0 ? Color.primary : Brand.secondaryText)
                                .textSelection(.enabled)
                        }
                        .accessibilityElement(children: .combine)
                    }
                    if !urls.isEmpty {
                        Text(t.webRemoteFirewall)
                            .font(.caption)
                            .foregroundStyle(Brand.secondaryText)
                            .fixedSize(horizontal: false, vertical: true)
                            .layarKey(t.webRemoteFirewall)
                    }
                }
            }
            setupSteps(t)
        }
    }

    /// Adding the page to the Home Screen comes before the code: on iPhone the
    /// Home Screen app keeps its own cookies, so a pairing made in Safari is lost.
    private func setupSteps(_ t: UIStrings) -> some View {
        let iPhone = phone.phone == .iPhone
        let steps = [t.webRemoteStepScan, iPhone ? t.webRemoteStepHomeIPhone : t.webRemoteStepHomeAndroid, t.webRemoteStepOpen]
        return VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(t.webRemoteSetupTitle)
                    .font(.subheadline.weight(.semibold))
                    .accessibilityAddTraits(.isHeader)
                    .layarKey(t.webRemoteSetupTitle)
                Spacer(minLength: 8)
                Picker(t.webRemotePhonePicker, selection: $phone.phone) {
                    Text(t.webRemoteIPhone).tag(WebRemotePhone.iPhone)
                    Text(t.webRemoteAndroid).tag(WebRemotePhone.android)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .layarKey(t.webRemotePhonePicker)
            }
            ForEach(Array(steps.enumerated()), id: \.offset) { index, step in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(t.webRemoteStepNumber(index + 1))
                        .monospacedDigit()
                    Text(step)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .font(.callout)
                .accessibilityElement(children: .combine)
                .layarKey(t.webRemoteStepNumber(index + 1) + " " + step)
            }
            Text(iPhone ? t.webRemoteOrderIPhone : t.webRemoteOrderAndroid)
                .font(.callout)
                .foregroundStyle(Brand.secondaryText)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func codeSection(_ t: UIStrings) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(t.webRemoteCodeTitle)
                .font(.subheadline.weight(.semibold))
                .accessibilityAddTraits(.isHeader)
                .layarKey(t.webRemoteCodeTitle)
            HStack(alignment: .firstTextBaseline, spacing: 14) {
                if settings.locked {
                    Text(t.webRemoteLocked).foregroundStyle(Brand.errorText)
                        .fixedSize(horizontal: false, vertical: true)
                } else if let code = settings.code {
                    Text(code)
                        .font(.system(size: 28, weight: .semibold, design: .monospaced))
                        .tracking(4)
                        .textSelection(.enabled)
                        .accessibilityLabel(t.webRemoteCodeLabel(code))
                        .layarKey(t.webRemoteCodeLabel(code))
                } else {
                    Text(t.webRemoteCodeExpired)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Spacer(minLength: 0)
                Button(t.webRemoteNewCode) { settings.actions.newCode() }
                    .buttonStyle(HouseButtonStyle())
                    .layarKey(t.webRemoteNewCode)
            }
            if !settings.locked {
                Text(t.webRemoteCodeNote)
                    .font(.caption)
                    .foregroundStyle(Brand.secondaryText)
            }
        }
    }

    private func devicesSection(_ t: UIStrings) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(t.webRemoteDevicesTitle)
                .font(.subheadline.weight(.semibold))
                .accessibilityAddTraits(.isHeader)
            HStack {
                Text(t.webRemoteDevices(settings.deviceCount))
                Spacer()
                Button(t.webRemoteForgetAll, role: .destructive) {
                    settings.actions.forgetAll()
                    // Read here, not on a change: a second failure in a row leaves forgetFailed true.
                    if settings.forgetFailed { announcer.say(t.webRemoteForgetFailed) }
                }
                    .buttonStyle(HouseButtonStyle())
                    .disabled(!RemoteDevicesFile.canForget(count: settings.deviceCount, failed: settings.forgetFailed))
            }
            if settings.forgetFailed {
                Text(t.webRemoteForgetFailed)
                    .font(.caption)
                    .foregroundStyle(Brand.errorText)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func portSection(_ t: UIStrings) -> some View {
        let typed = RemotePort.parse(port.text)
        let failedOnPort: Bool = { if case .failed = settings.status { return true } else { return false } }()
        let usable = RemotePort.toUse(port.text, current: settings.port, failed: failedOnPort)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text(t.webRemotePort).accessibilityHidden(true)
                TextField(t.webRemotePort, text: $port.text)
                    .focused($portFocused)
                    .modifier(HouseFieldLook(focused: portFocused))
                    .frame(width: 80)
                    .accessibilityLabel(t.webRemotePort)
                    .layarKey(t.webRemotePort)
                    .onSubmit { if let usable { settings.actions.usePort(usable) } }
                Button(t.webRemoteUsePort) { if let usable { settings.actions.usePort(usable) } }
                    .buttonStyle(HouseButtonStyle())
                    .layarKey(t.webRemoteUsePort)
                    .disabled(usable == nil)
            }
            if typed == nil {
                Text(t.webRemotePortRange)
                    .font(.caption)
                    .foregroundStyle(Brand.errorText)
            }
        }
    }
}

/// A QR code from Core Image's built-in generator, one point per module;
/// the view scales it up without smoothing.
enum QRCodeImage {
    static func make(_ text: String) -> NSImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage,
              let image = CIContext().createCGImage(output, from: output.extent) else { return nil }
        return NSImage(cgImage: image, size: output.extent.size)
    }
}
