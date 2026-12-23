import AVFoundation
import UIKit

/// One surface and renderer per connection, never re-used after cancellation.
/// Rust calls submit serially on one media thread. The lock only guards lifecycle and counters.
final class ViewerMedia: @unchecked Sendable {
    @MainActor let view: VideoView
    @MainActor private let samples: AVSampleBufferVideoRenderer
    private let lock = NSLock()
    private var active = true
    private var failures = 0
    private var rejectedFormat = false
    private var audioConfigured = false
    private var auxiliaryEpoch: UInt64?
    private var video: VideoRenderer!
    let audio = ViewerAudio()
    let codec: ViewerCodec
    let pictureMode: ViewerPictureMode

    @MainActor init(codec: ViewerCodec = .h264, pictureMode: ViewerPictureMode = .standard, onKeyframe: @escaping () -> Void) {
        self.codec = codec
        self.pictureMode = codec == .h264 ? pictureMode : .standard
        view = VideoView(frame: .zero)
        samples = view.displayLayer.sampleBufferRenderer
        video = VideoRenderer(layer: view.displayLayer, codec: codec.rendererCodec, onFailure: { [weak self] in
            self?.lock.withLock { self?.failures += 1 }
        }, onUnsupportedPicture: { [weak self] in
            self?.lock.withLock { self?.rejectedFormat = true }
        }, onNeedIdr: onKeyframe)
    }

    var isActive: Bool { lock.withLock { active } }
    var formatRejected: Bool { lock.withLock { rejectedFormat } }
    var epoch: UInt64? { lock.withLock { active ? auxiliaryEpoch : nil } }
    func installEpoch(_ epoch: UInt64) { lock.withLock { if active { auxiliaryEpoch = epoch } } }

    /// Called synchronously before Rust starts any media callbacks.
    func configure(_ format: ViewerFormat) -> Bool {
        guard isActive else { return false }
        guard format.isSupported(as: codec) else {
            lock.withLock { rejectedFormat = true }
            return false
        }
        if codec == .hevc { video.expectHEVCPicture(width: format.width, height: format.height) }
        // Again when the host's monitor turns with the screen: the sound goes on as it was.
        if lock.withLock({ () -> Bool in defer { audioConfigured = true }; return audioConfigured }) { return true }
        audio.configure(channels: format.audio_channels, sampleRate: format.audio_sample_rate)
        return true
    }
    func deactivate() {
        let wasActive = lock.withLock {
            let wasActive = active
            active = false
            return wasActive
        }
        if wasActive { audio.stop() }
    }

    /// Rust must have joined the worker before this clears the final picture.
    func finish() {
        deactivate()
        video.reset()
        audio.drain()
    }

    func submit(_ buffer: UnsafeBufferPointer<UInt8>, frame: UInt32, key: Bool, wait: UInt64 = 0) {
        guard isActive else { return }
        video.submit(buffer, frame: frame, keyframe: key, wait: wait)
    }

    var errorCount: Int { lock.withLock { failures } }

    @MainActor var firstFrameReady: Bool {
        if #available(iOS 17.4, *) { view.displayLayer.isReadyForDisplay } else { false }
    }

    @MainActor var rendererIsProcessing: Bool { samples.status == .rendering }

    @MainActor func performance() async -> (presented: Int, corrupted: Int)? {
        guard #available(iOS 17.4, *), let metrics = await samples.videoPerformanceMetrics else { return nil }
        return (max(0, metrics.totalNumberOfFrames - metrics.numberOfDroppedFrames), metrics.numberOfCorruptedFrames)
    }
}
