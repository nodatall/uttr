import AppKit
#if canImport(ScreenCaptureKit)
import ScreenCaptureKit
#endif

private extension NSScreen {
    var displayID: CGDirectDisplayID? {
        (deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
    }
}

private struct MeetingDisplay: Encodable {
    let id: CGDirectDisplayID
    let name: String
    let thumbnail: String?
}

@MainActor
private final class DisplayPicker: NSObject {
    static let shared = DisplayPicker()
    var previews: Task<Void, Never>?
    private var panel: NSPanel?

    override init() {
        super.init()
        for name in [NSApplication.didResignActiveNotification,
                     NSWindow.didResignKeyNotification,
                     NSApplication.didChangeScreenParametersNotification] {
            NotificationCenter.default.addObserver(
                self, selector: #selector(clearOutline(_:)), name: name, object: nil
            )
        }
    }

    @objc private func clearOutline(_ notification: Notification) {
        hide()
    }

    private func hide() {
        panel?.orderOut(nil)
        panel = nil
    }

    func close() {
        previews?.cancel()
        previews = nil
        hide()
    }

    func outline(_ id: CGDirectDisplayID) {
        hide()
        guard id != 0, previews != nil, NSApp.isActive, NSApp.keyWindow != nil,
              let screen = NSScreen.screens.first(where: { $0.displayID == id }) else { return }

        let border = NSPanel(
            contentRect: screen.frame, styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered, defer: false
        )
        border.isOpaque = false
        border.backgroundColor = .clear
        border.hasShadow = false
        border.ignoresMouseEvents = true
        border.level = .screenSaver
        border.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        border.contentView?.wantsLayer = true
        border.contentView?.layer?.borderWidth = 5
        border.contentView?.layer?.borderColor = NSColor(
            srgbRed: 0.40, green: 0.84, blue: 0.64, alpha: 1
        ).cgColor
        border.setFrame(screen.frame, display: false)
        border.orderFrontRegardless()
        panel = border
    }

    #if canImport(ScreenCaptureKit)
    @available(macOS 15.0, *)
    func displays() async -> [MeetingDisplay] {
        guard CGPreflightScreenCaptureAccess(),
              let content = try? await SCShareableContent.excludingDesktopWindows(
                false, onScreenWindowsOnly: true
              ) else { return [] }

        let displays = NSScreen.screens.compactMap { screen -> (String, SCDisplay)? in
            guard let display = content.displays.first(where: {
                $0.displayID == screen.displayID
            }) else { return nil }
            return (screen.localizedName, display)
        }
        var result: [MeetingDisplay] = []
        for (index, (name, display)) in displays.enumerated() {
            guard !Task.isCancelled else { return [] }
            // A sole monitor never needs a screenshot. Number identical models distinctly.
            let label = displays.filter { $0.0 == name }.count > 1 ? "\(name) (\(index + 1))" : name
            let thumbnail = displays.count > 1 ? await preview(display) : nil
            result.append(MeetingDisplay(id: display.displayID, name: label, thumbnail: thumbnail))
        }
        return result
    }

    @available(macOS 15.0, *)
    private func preview(_ display: SCDisplay) async -> String? {
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let config = SCStreamConfiguration()
        let scale = min(440.0 / Double(display.width), 275.0 / Double(display.height))
        config.width = max(1, Int(Double(display.width) * scale))
        config.height = max(1, Int(Double(display.height) * scale))
        config.showsCursor = false
        guard let image = try? await SCScreenshotManager.captureImage(
            contentFilter: filter, configuration: config
        ) else { return nil }
        return NSBitmapImageRep(cgImage: image)
            .representation(using: .jpeg, properties: [.compressionFactor: 0.75])?
            .base64EncodedString()
    }
    #endif
}

@_cdecl("uttr_meeting_displays")
public func uttrMeetingDisplays(
    _ context: UnsafeMutableRawPointer,
    _ reply: @escaping @convention(c) (UnsafeMutableRawPointer, UnsafePointer<CChar>) -> Void
) {
    DispatchQueue.main.async {
        let picker = DisplayPicker.shared
        picker.close()
        picker.previews = Task { @MainActor in
            var displays: [MeetingDisplay] = []
            #if canImport(ScreenCaptureKit)
            if #available(macOS 15.0, *) {
                displays = await picker.displays()
            }
            #endif
            let json = try? JSONEncoder().encode(Task.isCancelled ? [] : displays)
            let value = json.flatMap { String(data: $0, encoding: .utf8) } ?? "[]"
            value.withCString { reply(context, $0) }
        }
    }
}

@_cdecl("uttr_meeting_display_outline")
public func uttrMeetingDisplayOutline(_ id: CGDirectDisplayID, _ close: Int32) {
    let update = { @MainActor in
        if close != 0 {
            DisplayPicker.shared.close()
        } else {
            DisplayPicker.shared.outline(id)
        }
    }
    if Thread.isMainThread {
        MainActor.assumeIsolated { update() }
    } else {
        DispatchQueue.main.sync { update() }
    }
}

func meetingDisplayIsActive(_ id: CGDirectDisplayID) -> Bool {
    // Core Graphics can return -1 for an unknown display.
    id != 0 && CGDisplayIsActive(id) == 1
}

@_cdecl("uttr_meeting_display_is_active")
public func uttrMeetingDisplayIsActive(_ id: CGDirectDisplayID) -> Int32 {
    if #available(macOS 15.0, *), meetingDisplayIsActive(id),
       CGPreflightScreenCaptureAccess() { return 1 }
    return 0
}
