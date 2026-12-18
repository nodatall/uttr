import AVFoundation
import CoreGraphics
import CoreImage
import CoreMedia
import Darwin
import Foundation
#if canImport(ScreenCaptureKit)
import ScreenCaptureKit
#endif

// Accessed on the screen output queue. Never give the encoder a ScreenCaptureKit
// surface. Even a stalled encoder then leaves the stream and JPEG sampler running.
@available(macOS 15.0, *)
final class MeetingVideo {
    private let url: URL
    private let originNS: UInt64
    private let renderer = CIContext(options: [.cacheIntermediates: false])
    private let closing = DispatchGroup()
    private var writer: AVAssetWriter?
    private var adaptor: AVAssetWriterInputPixelBufferAdaptor?
    private var lastFrame: CVPixelBuffer?
    private var black: CVPixelBuffer?
    private var pendingGap: CMTime?
    private var lastTime = CMTime.invalid
    private(set) var failed = false

    init(folder: URL, originNS: UInt64) {
        self.url = folder.appendingPathComponent("screen.mov")
        self.originNS = originNS
    }

    private func time(_ ns: UInt64) -> CMTime {
        CMTime(value: Int64(max(originNS, ns) - originNS), timescale: 1_000_000_000)
    }

    private func nextTime(_ ns: UInt64) -> CMTime {
        // A synthetic idle tick can narrowly precede delivery of an older
        // source timestamp. Keep the source frame instead of retrying forever.
        let pts = time(ns)
        let step = CMTime(value: 1, timescale: 600)
        return lastTime.isValid ? max(pts, lastTime + step) : max(pts, step)
    }

    private func start(_ pixels: CVPixelBuffer) throws {
        let folder = try url.deletingLastPathComponent().resourceValues(
            forKeys: [.isDirectoryKey, .isSymbolicLinkKey])
        guard folder.isDirectory == true, folder.isSymbolicLink != true,
              (try? FileManager.default.attributesOfItem(atPath: url.path)) == nil
        else { throw CocoaError(.fileWriteFileExists) }
        let width = CVPixelBufferGetWidth(pixels) & ~1
        let height = CVPixelBufferGetHeight(pixels) & ~1
        let writer = try AVAssetWriter(outputURL: url, fileType: .mov)
        writer.movieFragmentInterval = CMTime(seconds: 2, preferredTimescale: 600)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoCompressionPropertiesKey: [
                AVVideoAllowFrameReorderingKey: false,
                AVVideoExpectedSourceFrameRateKey: 15,
                AVVideoMaxKeyFrameIntervalDurationKey: 2,
            ],
        ])
        input.expectsMediaDataInRealTime = true
        let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input,
            sourcePixelBufferAttributes: [
                kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
                kCVPixelBufferWidthKey as String: width,
                kCVPixelBufferHeightKey as String: height,
                kCVPixelBufferIOSurfacePropertiesKey as String: [:],
            ])
        guard writer.canAdd(input) else { throw CocoaError(.fileWriteUnknown) }
        writer.add(input)
        guard writer.startWriting() else { throw CocoaError(.fileWriteUnknown) }
        writer.startSession(atSourceTime: .zero)
        self.writer = writer
        self.adaptor = adaptor
        black = copyFrame(CIImage(color: .black))
        guard black != nil else { throw CocoaError(.fileWriteUnknown) }
    }

    private func copyFrame(_ source: CIImage) -> CVPixelBuffer? {
        var destination: CVPixelBuffer?
        guard let pool = adaptor?.pixelBufferPool,
              CVPixelBufferPoolCreatePixelBuffer(nil, pool, &destination) == kCVReturnSuccess,
              let destination else { return nil }
        renderer.render(source, to: destination)
        return destination
    }

    private func write(_ pixels: CVPixelBuffer, at pts: CMTime) -> Bool {
        guard let adaptor, writer?.status == .writing else { failed = true; return false }
        guard !lastTime.isValid || pts > lastTime, adaptor.assetWriterInput.isReadyForMoreMediaData,
              adaptor.append(pixels, withPresentationTime: pts) else {
            failed = writer?.status != .writing
            return false
        }
        lastFrame = pixels
        lastTime = pts
        return true
    }

    @discardableResult
    func append(_ pixels: CVPixelBuffer, at ns: UInt64) -> Bool {
        guard !failed else { return false }
        if writer == nil {
            do { try start(pixels) } catch { failed = true; return false }
        }
        guard flushGap() else { return false }
        let pts = nextTime(ns)
        if !lastTime.isValid, let black {
            // A late first screen sample must never shift speech or appear at t=0.
            guard write(black, at: .zero) else { return false }
        }
        guard adaptor?.assetWriterInput.isReadyForMoreMediaData == true,
              let copy = copyFrame(CIImage(cvPixelBuffer: pixels)) else {
            failed = writer?.status != .writing
            return false
        }
        return write(copy, at: pts)
    }

    func gap(_ ns: UInt64) {
        guard black != nil, pendingGap == nil else { return }
        pendingGap = nextTime(ns)
        _ = flushGap()
    }

    // Never let the next real desktop frame overtake an interruption just
    // because the encoder happened to be busy at the start of the gap.
    private func flushGap() -> Bool {
        guard let pendingGap, let black else { return true }
        guard write(black, at: pendingGap) else { return false }
        self.pendingGap = nil
        return true
    }

    func tick(_ ns: UInt64) {
        guard flushGap() else { return }
        // On a static display there may be only one real frame in the whole
        // meeting. Keep writing fragments even then, independent of JPEG work.
        if let lastFrame, (time(ns) - lastTime).seconds >= 1 {
            _ = write(lastFrame, at: time(ns))
        }
    }

    func finish(_ ns: UInt64) {
        guard let writer, writer.status == .writing else { return }
        guard lastTime.isValid else { writer.cancelWriting(); return }
        if time(ns) > lastTime { writer.endSession(atSourceTime: time(ns)) }
        adaptor?.assetWriterInput.markAsFinished()
        lastFrame = nil
        closing.enter()
        writer.finishWriting { [closing] in closing.leave() }
    }

    func waitUntilFinished() {
        closing.wait()
        if let writer, writer.status != .completed { failed = true }
    }

    // Only called on a blocking worker. Encode the WAV as AAC and copy the
    // compressed video unchanged. Never replace the source on an export failure.
    static func mux(folder: URL, audio: URL, cancelled: () -> Bool) -> Bool {
        let capture = folder.appendingPathComponent("screen.mov")
        let sound = folder.appendingPathComponent("\(UUID().uuidString).m4a")
        let temporary = folder.appendingPathComponent("\(UUID().uuidString).mp4")
        let output = folder.appendingPathComponent("recording.mp4")
        let files = FileManager.default
        guard !files.fileExists(atPath: sound.path), !files.fileExists(atPath: output.path)
        else { return false }
        defer {
            try? files.removeItem(at: sound)
            try? files.removeItem(at: temporary)
        }
        do {
            let composition = AVMutableComposition()
            let video = AVURLAsset(url: capture)
            guard let track = video.tracks(withMediaType: .video).first,
                  let destination = composition.addMutableTrack(
                    withMediaType: .video, preferredTrackID: kCMPersistentTrackID_Invalid)
            else { return false }
            try destination.insertTimeRange(track.timeRange, of: track, at: track.timeRange.start)
            guard export(AVURLAsset(url: audio), preset: AVAssetExportPresetAppleM4A,
                         to: sound, type: .m4a, cancelled: cancelled) else { return false }
            let encoded = AVURLAsset(url: sound)
            guard let audioTrack = encoded.tracks(withMediaType: .audio).first,
                  let audioDestination = composition.addMutableTrack(
                    withMediaType: .audio, preferredTrackID: kCMPersistentTrackID_Invalid)
            else { return false }
            try audioDestination.insertTimeRange(audioTrack.timeRange, of: audioTrack, at: .zero)
            // AVFoundation can trim an AAC-only tail by its encoder delay on
            // passthrough. Hold the opening black keyframe over any trailing
            // audio when the last audio callback crossed the Stop boundary.
            let extra = audioTrack.timeRange.duration - track.timeRange.end
            let slice = CMTime(value: 1, timescale: 600)
            if extra >= slice {
                try destination.insertTimeRange(CMTimeRange(start: .zero, duration: slice),
                                                of: track, at: track.timeRange.end)
                destination.scaleTimeRange(CMTimeRange(start: track.timeRange.end, duration: slice),
                                           toDuration: extra)
            }
            guard export(composition, preset: AVAssetExportPresetPassthrough,
                         to: temporary, type: .mp4, cancelled: cancelled) else { return false }
            let movie = AVURLAsset(url: temporary)
            guard !cancelled(), movie.isPlayable, !movie.tracks(withMediaType: .video).isEmpty,
                  !movie.tracks(withMediaType: .audio).isEmpty else { return false }
            try files.moveItem(at: temporary, to: output)
            return true
        } catch {
            return false
        }
    }

    private static func export(_ asset: AVAsset, preset: String, to url: URL,
                               type: AVFileType, cancelled: () -> Bool) -> Bool {
        guard !cancelled() else { return false }
        guard let exporter = AVAssetExportSession(asset: asset, presetName: preset) else { return false }
        exporter.outputURL = url
        exporter.outputFileType = type
        let finished = DispatchSemaphore(value: 0)
        exporter.exportAsynchronously { finished.signal() }
        while finished.wait(timeout: .now() + .milliseconds(100)) == .timedOut {
            if cancelled() {
                exporter.cancelExport()
                finished.wait()
                return false
            }
        }
        return exporter.status == .completed
    }
}

public typealias MeetingScreenCallback = @convention(c) (
    UInt, Int32, UInt64, Double, Double, UnsafePointer<UInt8>?, UInt
) -> Void

#if canImport(ScreenCaptureKit)
@available(macOS 15.0, *)
private final class MeetingScreen: NSObject, SCStreamOutput, SCStreamDelegate {
    // Keep these values in sync with meeting_feed.rs.
    enum Event: Int32 {
        case started = 1, jpeg, cursor, gap, stopped, failed, disconnected, videoStarted, videoFailed
        case imageFailed, resumed
    }

    private let video: MeetingVideo
    private var retryFrame: (CVPixelBuffer, UInt64)?
    private var recording = false
    private var videoFailed = false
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
    private var interruptionCount = 0
    private var encoding = false
    private var latest: (CVPixelBuffer, UInt64)?
    private let requested = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)

    init(_ id: CGDirectDisplayID, _ folder: URL, _ originNS: UInt64,
         _ callback: @escaping MeetingScreenCallback, _ context: UInt) {
        self.video = MeetingVideo(folder: folder, originNS: originNS)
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
                guard meetingDisplayIsActive(self.id) else { self.end(.disconnected); return }
                guard let content else { self.end(.failed); return }
                guard let display = content.displays.first(where: { $0.displayID == self.id }) else {
                    self.end(.disconnected)
                    return
                }
                let filter = SCContentFilter(display: display, excludingWindows: [])
                let config = SCStreamConfiguration()
                let scale = min(1, 3840 / Double(max(display.width, display.height)))
                config.width = Int(Double(display.width) * scale) & ~1
                config.height = Int(Double(display.height) * scale) & ~1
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
            self.end(meetingDisplayIsActive(self.id) ? .failed : .disconnected)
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
            if !interrupted {
                interruptionCount += 1
                let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
                video.gap(now)
                send(.gap, now)
            }
            interrupted = true
            retryFrame = nil
            latest = nil
            return
        }

        let time = CMTimeConvertScale(sample.presentationTimeStamp, timescale: 1_000_000_000,
                                      method: .default).value
        guard time > 0 else { return }
        if !started {
            send(.started, UInt64(time))
        } else if interrupted {
            send(.resumed, UInt64(time))
        }
        record(pixels, at: UInt64(time))
        started = true
        interrupted = false
        latest = (pixels, UInt64(time))
    }

    private func record(_ pixels: CVPixelBuffer, at ns: UInt64) {
        if video.append(pixels, at: ns) {
            retryFrame = nil
            if !recording {
                recording = true
                send(.videoStarted, ns)
            }
        } else if video.failed {
            reportVideoFailure(ns)
        } else {
            // Coalesce to the newest surface (also held by latest) until the
            // encoder is ready, including a lone frame on a static display.
            retryFrame = (pixels, ns)
        }
    }

    private func reportVideoFailure(_ ns: UInt64) {
        guard video.failed, !videoFailed else { return }
        retryFrame = nil
        videoFailed = true
        send(.videoFailed, ns)
    }

    private var tickCount = 0
    private func tick() {
        guard timer != nil else { return }
        let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
        if let (pixels, ns) = retryFrame {
            record(pixels, at: ns)
        } else {
            video.tick(now)
            reportVideoFailure(now)
        }
        guard !ended else { return }
        guard meetingDisplayIsActive(id) else { end(.disconnected); return }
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
        let interruptions = interruptionCount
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
                // A gap can start and end while this older frame is encoding.
                guard !self.ended, self.interruptionCount == interruptions else { return }
                guard let data, !data.isEmpty else { self.send(.imageFailed, time); return }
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

    private func end(_ reason: Event, at ns: UInt64 = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)) {
        guard !ended else { return }
        ended = true
        retryFrame = nil
        latest = nil
        // A disconnect ends real coverage, not the meeting. Preserve a black
        // tail on the same clock while microphone and system audio continue.
        if reason != .stopped { video.gap(ns) }
        send(reason, ns)
        stream?.stopCapture { _ in }
        stream = nil
    }

    // Stop only queues work. The blocking close fences Rust callbacks before
    // the feed releases its context and waits for fragmented video to finalize.
    private func finish(_ ns: UInt64) {
        guard let timer else { return }
        timer.cancel()
        self.timer = nil
        end(.stopped, at: ns)
        video.finish(ns)
    }

    func stop(_ ns: UInt64) { output.async { self.finish(ns) } }

    func close() {
        output.sync {
            let now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
            finish(now)
            video.waitUntilFinished()
            reportVideoFailure(now)
        }
    }
}
#endif

@_cdecl("uttr_meeting_screen_start")
public func uttrMeetingScreenStart(
    _ id: UInt32, _ folder: UnsafePointer<CChar>, _ originNS: UInt64,
    _ callback: @escaping MeetingScreenCallback, _ context: UInt
) -> UnsafeMutableRawPointer? {
    #if canImport(ScreenCaptureKit)
    if #available(macOS 15.0, *) {
        let path = URL(fileURLWithPath: String(cString: folder), isDirectory: true)
        let screen = MeetingScreen(id, path, originNS, callback, context)
        screen.start()
        return Unmanaged.passRetained(screen).toOpaque()
    }
    #endif
    return nil
}

@_cdecl("uttr_meeting_screen_stop")
public func uttrMeetingScreenStop(_ handle: UnsafeMutableRawPointer, _ ns: UInt64) {
    #if canImport(ScreenCaptureKit)
    if #available(macOS 15.0, *) {
        Unmanaged<MeetingScreen>.fromOpaque(handle).takeUnretainedValue().stop(ns)
    }
    #endif
}

@_cdecl("uttr_meeting_screen_close")
public func uttrMeetingScreenClose(_ handle: UnsafeMutableRawPointer) {
    #if canImport(ScreenCaptureKit)
    if #available(macOS 15.0, *) {
        Unmanaged<MeetingScreen>.fromOpaque(handle).takeRetainedValue().close()
    }
    #endif
}

@_cdecl("uttr_meeting_screen_mux")
public func uttrMeetingScreenMux(
    _ folder: UnsafePointer<CChar>, _ audio: UnsafePointer<CChar>,
    _ cancelled: @convention(c) (UInt) -> Bool, _ context: UInt
) -> Bool {
    if #available(macOS 15.0, *) {
        return MeetingVideo.mux(
            folder: URL(fileURLWithPath: String(cString: folder), isDirectory: true),
            audio: URL(fileURLWithPath: String(cString: audio)), cancelled: { cancelled(context) })
    }
    return false
}
