// Only on a proof branch: where Tab leaves a control in a column built as the
// main window's FadingScroll, today and with two candidate repairs.
import AppKit
import SwiftUI

let fade: CGFloat = 12
let viewHeight: CGFloat = 300

struct Fades: Equatable {
    var top: CGFloat
    var bottom: CGFloat
    static func of(content: CGFloat, top: CGFloat, height: CGFloat) -> Fades {
        func strength(_ hidden: CGFloat) -> CGFloat { min(max(hidden / fade, 0), 1) }
        return Fades(top: strength(top), bottom: strength(content - top - height))
    }
}

final class Seen: ObservableObject {
    @Published var fades = Fades(top: 0, bottom: 0)
    var frames: [Int: CGRect] = [:]
    var focus: Int?
    var geometry = "none"
}

enum Way: String, CaseIterable { case today, margins, safe }

struct Rows: View {
    let count: Int
    let seen: Seen
    @FocusState private var focused: Int?
    @StateObject private var box = Value()

    final class Value: ObservableObject {
        @Published var volume = 0.5
        @Published var text = "0"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(0..<count, id: \.self) { n in
                Group {
                    if n % 4 == 1 {
                        Slider(value: $box.volume)
                    } else if n % 4 == 3 {
                        TextField("ms", text: $box.text)
                    } else {
                        Button { } label: { Text("Row \(n)").frame(maxWidth: .infinity, minHeight: 36) }
                            .buttonStyle(.plain)
                    }
                }
                .frame(height: 36)
                .focused($focused, equals: n)
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .named("view")) } action: { seen.frames[n] = $0 }
            }
        }
        .onChange(of: focused) { _, now in seen.focus = now }
    }
}

struct Column: View {
    let way: Way
    let count: Int
    @ObservedObject var seen: Seen

    var body: some View {
        GeometryReader { viewport in
            scroll(viewport.size.height)
        }
        .coordinateSpace(name: "view")
        .mask(VStack(spacing: 0) {
            LinearGradient(colors: [.black.opacity(1 - seen.fades.top), .black], startPoint: .top, endPoint: .bottom)
                .frame(height: fade)
            Color.black
            LinearGradient(colors: [.black, .black.opacity(1 - seen.fades.bottom)], startPoint: .top, endPoint: .bottom)
                .frame(height: fade)
        })
    }

    @ViewBuilder private func scroll(_ height: CGFloat) -> some View {
        switch way {
        case .today:
            watched(ScrollView {
                Rows(count: count, seen: seen)
                    .padding(.bottom, fade)
                    .frame(maxWidth: .infinity, minHeight: height.rounded(.down), alignment: .topLeading)
            })
        case .margins:
            watched(ScrollView {
                Rows(count: count, seen: seen)
                    .padding(.bottom, fade)
                    .frame(maxWidth: .infinity, minHeight: height.rounded(.down), alignment: .topLeading)
                    .padding([.top, .bottom], -fade)
            }
            .contentMargins(.vertical, fade, for: .scrollContent))
        case .safe:
            watched(ScrollView {
                Rows(count: count, seen: seen)
                    .frame(maxWidth: .infinity, minHeight: height.rounded(.down) - fade, alignment: .topLeading)
                    .padding(.top, -fade)
            }
            .safeAreaPadding(.vertical, fade))
        }
    }

    private func watched(_ scroll: some View) -> some View {
        scroll
            .scrollIndicators(.never)
            .scrollBounceBehavior(.basedOnSize)
            .onScrollGeometryChange(for: ScrollGeometry.self) { $0 } action: { _, geometry in
                let insets = geometry.contentInsets
                seen.geometry = "content \(geometry.contentSize.height) offset \(geometry.contentOffset.y) "
                    + "visible \(geometry.visibleRect.minY)...\(geometry.visibleRect.maxY) insets \(insets.top)/\(insets.bottom) container \(geometry.containerSize.height)"
                let content = geometry.contentSize.height + insets.top + insets.bottom
                seen.fades = Fades.of(content: content, top: geometry.contentOffset.y + insets.top, height: geometry.containerSize.height)
            }
    }
}

@MainActor func spin(_ seconds: Double) {
    RunLoop.main.run(until: Date(timeIntervalSinceNow: seconds))
}

@MainActor func scrollView(in view: NSView) -> NSScrollView? {
    if let scroll = view as? NSScrollView { return scroll }
    return view.subviews.lazy.compactMap { scrollView(in: $0) }.first
}

@MainActor func press(_ window: NSWindow, shift: Bool) {
    for type in [NSEvent.EventType.keyDown, .keyUp] {
        let event = NSEvent.keyEvent(with: type, location: .zero, modifierFlags: shift ? .shift : [],
                                     timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                                     context: nil, characters: shift ? "\u{19}" : "\t",
                                     charactersIgnoringModifiers: shift ? "\u{19}" : "\t", isARepeat: false, keyCode: 48)!
        NSApp.sendEvent(event)
    }
}

@MainActor func focusFrame(_ window: NSWindow) -> String {
    #if AX2
    let focused: Any? = NSApp.accessibilityFocusedUIElement
    #elseif AX1
    let focused: Any? = NSApp.accessibilityApplicationFocusedUIElement()
    #else
    let focused: Any? = nil
    #endif
    guard let element = focused as? NSAccessibilityProtocol else {
        return focused.map { "\(type(of: $0))" } ?? "none"
    }
    let frame = element.accessibilityFrame()
    let top = window.contentLayoutRect.height - (frame.maxY - window.frame.minY)
    return "\(type(of: element)) top \(top) height \(frame.height)"
}

@MainActor func state(_ label: String, _ seen: Seen, _ window: NSWindow) {
    let frame = seen.focus.flatMap { seen.frames[$0] }
    let place = frame.map { "top \($0.minY) bottom \($0.maxY)" } ?? "no frame"
    print("\(label): focus \(seen.focus.map(String.init) ?? "nil") \(place) | fades \(seen.fades.top)/\(seen.fades.bottom) | "
        + "\(seen.geometry) | ax \(focusFrame(window)) | responder \(window.firstResponder.map { String(describing: type(of: $0)) } ?? "nil")")
}

@MainActor func shot(_ name: String) {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    process.arguments = ["-x", name + ".png"]
    try? process.run()
    process.waitUntilExit()
}

@MainActor func run() {
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    app.finishLaunching()
    app.activate(ignoringOtherApps: true)
    spin(1)
    print("full keyboard access \(app.isFullKeyboardAccessEnabled), system \(ProcessInfo.processInfo.operatingSystemVersionString)")
    for way in Way.allCases {
        for count in [4, 14] {
            let seen = Seen()
            let window = NSWindow(contentRect: NSRect(x: 200, y: 300, width: 360, height: viewHeight),
                                  styleMask: [.titled, .closable], backing: .buffered, defer: false)
            window.isReleasedWhenClosed = false
            window.contentView = NSHostingView(rootView: Column(way: way, count: count, seen: seen)
                .frame(width: 360, height: viewHeight).background(Color.white))
            window.makeKeyAndOrderFront(nil)
            spin(0.8)
            let label = "\(way.rawValue) \(count) rows"
            let scroll = scrollView(in: window.contentView!)
            print("\(label) at rest: key \(window.isKeyWindow), first row \(seen.frames[0].map { "\($0.minY)" } ?? "none"), "
                + "last row ends \(seen.frames[count - 1].map { "\($0.maxY)" } ?? "none"), fades \(seen.fades), \(seen.geometry), "
                + "clip \(scroll.map { "\($0.contentView.bounds) insets \($0.contentInsets) document \($0.documentView?.frame ?? .zero)" } ?? "none")")
            shot("\(way.rawValue)-\(count)-rest")
            for step in 1...(count + 2) {
                press(window, shift: false)
                spin(0.35)
                state("\(label) Tab \(step)", seen, window)
                if count > 4, [7, 8, 9].contains(step) { shot("\(way.rawValue)-\(count)-tab-\(step)") }
            }
            for step in 1...(count + 2) {
                press(window, shift: true)
                spin(0.35)
                state("\(label) Shift+Tab \(step)", seen, window)
                if count > 4, [8, 10].contains(step) { shot("\(way.rawValue)-\(count)-back-\(step)") }
            }
            window.orderOut(nil)
        }
    }
}

MainActor.assumeIsolated { run() }
fflush(stdout)
