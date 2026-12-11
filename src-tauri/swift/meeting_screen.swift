import CoreGraphics
import CoreImage
import CoreMedia
import Darwin
import Foundation
#if canImport(ScreenCaptureKit)
import ScreenCaptureKit
#endif

public typealias MeetingScreenCallback = @convention(c) (
    UInt, Int32, UInt64, Double, Double, UnsafePointer<UInt8>?, UInt
) -> Void

#if canImport(ScreenCaptureKit)
@available(macOS 15.0, *)
private final class MeetingScreen: NSObject, SCStreamOutput, SCStreamDelegate {
    // Keep these values in sync with meeting_feed.rs.
    enum Event: Int32 {
        case started = 1, jpeg, cursor, gap, stopped, failed, disconnected
    }

    private let id: CGDirectDisplayID
    private let context: UInt
    private let callback: MeetingScreenCallback
    private let output = DispatchQueue(label: "uttr.meeting.screen")
    private let images = DispatchQueue(label: "uttr.meeting.images", qos: .utility)
    private let renderer = CIContext(options: [.cacheIntermediates: false])
    private var stream: SCStream?
    private var timer: DispatchSourceTimer?
    private var ended = false
    private var started = false
    private var interrupted = false
    private var encoding = false
    private var latest: (CVPixelBuffer, UInt64)?
    private let requested = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)

    init(_ id: CGDirectDisplayID, _ callback: @escaping MeetingScreenCallback, _ context: UInt) {
        self.id = id
        self.context = context
        self.callback = callback
    }

    func start() {
        output.async { [self] in
            let timer = DispatchSource.makeTimerSource(queue: self.output)
            timer.schedule(deadline: .now(), repeating: .milliseconds(100))
            timer.setEventHandler { [weak self] in self?.tick() }
            self.timer = timer
            timer.resume()
        }
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) {
            [weak self] content, _ in
            guard let self else { return }
            self.output.async {
                guard !self.ended else { return }
                guard let content else { self.end(.failed); return }
                guard let display = content.displays.first(where: { $0.displayID == self.id }),
                      CGDisplayIsActive(self.id) != 0 else {
                    self.end(.disconnected)
                    return
                }
                let filter = SCContentFilter(display: display, excludingWindows: [])
                let config = SCStreamConfiguration()
                config.width = display.width
                config.height = display.height
                config.capturesAudio = false
                config.showsCursor = true
                config.minimumFrameInterval = CMTime(value: 1, timescale: 15)
                config.queueDepth = 5
                let stream = SCStream(filter: filter, configuration: config, delegate: self)
                do {
                    try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: self.output)
                    self.stream = stream
                    stream.startCapture { error in
                        self.output.async {
                            if self.ended {
                                // A Stop while ScreenCaptureKit was starting can race its completion.
                                if error == nil { stream.stopCapture { _ in } }
                            } else if error != nil {
                                self.end(.failed)
                            }
                        }
                    }
                } catch {
                    self.end(.failed)
                }
            }
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        output.async {
            self.end(CGDisplayIsActive(self.id) == 0 ? .disconnected : .failed)
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer,
                of type: SCStreamOutputType) {
        guard !ended, type == .screen, sample.isValid,
              let attachments = CMSampleBufferGetSampleAttachmentsArray(
                sample, createIfNecessary: false
              ) as? [[SCStreamFrameInfo: Any]],
              let rawStatus = attachments.first?[.status] as? Int,
              let status = SCFrameStatus(rawValue: rawStatus) else { return }
        if status == .idle || status == .started { return }
        guard status == .complete, let pixels = sample.imageBuffer,
              sample.presentationTimeStamp.isNumeric else {
            if !interrupted { send(.gap, clock_gettime_nsec_np(CLOCK_UPTIME_RAW)) }
            interrupted = true
            latest = nil
            return
        }

        let time = CMTimeConvertScale(sample.presentationTimeStamp, timescale: 1_000_000_000,
                                      method: .default).value
        guard time > 0 else { return }
        // A continuous video encoder can consume the original sample here. Only the
        // independent feed sampler coalesces changes while a JPEG is in progress.
        if !started { send(.started, UInt64(time)) }
        started = true
        interrupted = false
        latest = (pixels, UInt64(time))
    }

    private var tickCount = 0
    private func tick() {
        guard !ended else { return }
        let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        guard CGDisplayIsActive(id) != 0 else { end(.disconnected); return }
        guard started else {
            if now - requested > 8_000_000_000 { end(.failed) }
            return
        }
        guard !interrupted else { return }
        // No .complete callbacks are required for an unchanged desktop. Continue
        // sampling the pointer against the last real frame without redating it.
        let bounds = CGDisplayBounds(id)
        if let point = CGEvent(source: nil)?.location, !bounds.isEmpty, bounds.contains(point) {
            callback(context, Event.cursor.rawValue, now,
                     (point.x - bounds.minX) / bounds.width,
                     (point.y - bounds.minY) / bounds.height, nil, 0)
        } else {
            callback(context, Event.cursor.rawValue, now, -1, -1, nil, 0)
        }

        tickCount += 1
        guard tickCount % 3 == 1, !encoding, let (pixels, time) = latest else { return }
        latest = nil
        encoding = true
        images.async {
            let image = CIImage(cvPixelBuffer: pixels)
            let scale = min(1, 1600 / max(image.extent.width, image.extent.height))
            let data = self.renderer.jpegRepresentation(
                of: image.transformed(by: CGAffineTransform(scaleX: scale, y: scale)),
                colorSpace: CGColorSpace(name: CGColorSpace.sRGB)!,
                options: [kCGImageDestinationLossyCompressionQuality as CIImageRepresentationOption: 0.8]
            )
            self.output.async {
                self.encoding = false
                guard !self.ended, !self.interrupted else { return }
                guard let data else { self.send(.gap, time); return }
                data.withUnsafeBytes { bytes in
                    self.callback(self.context, Event.jpeg.rawValue, time, 0, 0,
                                  bytes.bindMemory(to: UInt8.self).baseAddress, UInt(bytes.count))
                }
            }
        }
    }

    private func send(_ event: Event, _ time: UInt64) {
        callback(context, event.rawValue, time, 0, 0, nil, 0)
    }

    private func end(_ reason: Event) {
        guard !ended else { return }
        ended = true
        timer?.cancel()
        timer = nil
        latest = nil
        send(reason, clock_gettime_nsec_np(CLOCK_UPTIME_RAW))
        stream?.stopCapture { _ in }
        stream = nil
    }

    // All callbacks run on output. Returning from this barrier releases the Rust
    // context even if startCapture, image conversion or stopCapture is still pending.
    func stop() { output.sync { end(.stopped) } }
}
#endif

@_cdecl("uttr_meeting_screen_start")
public func uttrMeetingScreenStart(
    _ id: UInt32, _ callback: @escaping MeetingScreenCallback, _ context: UInt
) -> UnsafeMutableRawPointer? {
    #if canImport(ScreenCaptureKit)
    if #available(macOS 15.0, *) {
        let screen = MeetingScreen(id, callback, context)
        screen.start()
        return Unmanaged.passRetained(screen).toOpaque()
    }
    #endif
    return nil
}

@_cdecl("uttr_meeting_screen_stop")
public func uttrMeetingScreenStop(_ handle: UnsafeMutableRawPointer) {
    #if canImport(ScreenCaptureKit)
    if #available(macOS 15.0, *) {
        Unmanaged<MeetingScreen>.fromOpaque(handle).takeRetainedValue().stop()
    }
    #endif
}
