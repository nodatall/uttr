import AppKit
import QuartzCore

// Paint each highlight once, clipped to the actual status icon. Core Animation
// then changes just the opacity, without a timer or per-frame tray updates.
func trayHighlights(art: CGImage, recording: Bool) -> [CALayer] {
    let light = recording
        ? CGColor(srgbRed: 1, green: 244 / 255, blue: 195 / 255, alpha: 1)
        : CGColor(srgbRed: 1, green: 242 / 255, blue: 1, alpha: 1)
    let space = CGColorSpace(name: CGColorSpace.sRGB)!
    guard let clear = light.copy(alpha: 0),
          let gradient = CGGradient(colorsSpace: space, colors: [light, clear] as CFArray,
                                    locations: nil) else { return [] }
    let bounds = CGRect(x: 0, y: 0, width: art.width, height: art.height)
    let radius = hypot(bounds.width, bounds.height) * 0.8
    let pulse = CAKeyframeAnimation(keyPath: "opacity")
    pulse.values = [0, 0.96, 0, 0]
    pulse.keyTimes = [0, 0.23, 0.55, 1]
    pulse.timingFunctions = Array(repeating: CAMediaTimingFunction(name: .easeInEaseOut), count: 3)
    pulse.duration = 1.8
    pulse.repeatCount = .infinity

    return [0.2, 0.8].enumerated().compactMap { index, x in
        guard let context = CGContext(data: nil, width: art.width, height: art.height,
                                      bitsPerComponent: 8, bytesPerRow: 0, space: space,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.clip(to: bounds, mask: art)
        let center = CGPoint(x: bounds.width * x, y: bounds.height * 0.8)
        context.drawRadialGradient(gradient, startCenter: center, startRadius: radius * 0.05,
                                   endCenter: center, endRadius: radius * 0.63,
                                   options: .drawsBeforeStartLocation)
        let layer = CALayer()
        layer.contents = context.makeImage()
        layer.opacity = 0
        pulse.timeOffset = Double(index) * pulse.duration / 2
        layer.add(pulse, forKey: "pulse")
        return layer
    }
}

@MainActor
private final class TrayPulse: NSObject {
    static let shared = TrayPulse()
    weak var button: NSStatusBarButton?
    var recording = false
    private var highlights: [CALayer] = []

    override init() {
        super.init()
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(update), name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
    }

    @objc func update() {
        highlights.forEach { $0.removeFromSuperlayer() }
        highlights.removeAll()
        guard let button, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion,
              let image = button.image,
              let art = image.cgImage(forProposedRect: nil, context: nil, hints: nil)
        else { return }
        button.wantsLayer = true
        guard let host = button.layer else { return }
        let rect = button.cell?.imageRect(forBounds: button.bounds) ?? button.bounds
        highlights = trayHighlights(art: art, recording: recording)
        for layer in highlights {
            layer.frame = CGRect(x: rect.midX - image.size.width / 2,
                                 y: rect.midY - image.size.height / 2,
                                 width: image.size.width, height: image.size.height)
            layer.autoresizingMask = [.layerMinXMargin, .layerMaxXMargin, .layerMinYMargin, .layerMaxYMargin]
            host.addSublayer(layer)
        }
    }
}

@MainActor
@_cdecl("uttr_set_tray_pulse")
func setTrayPulse(_ button: NSStatusBarButton?, _ recording: Bool) {
    let pulse = TrayPulse.shared
    pulse.button = button
    pulse.recording = recording
    pulse.update()
}
