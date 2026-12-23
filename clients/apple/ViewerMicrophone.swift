import AVFoundation
import SwiftUI

/// This device's microphone, recorded for the PC (GAME-10): mono at 48 kHz, in pieces of about 10 ms.
/// The core sends it while the host takes it.
final class MicrophoneCapture: @unchecked Sendable {
    private let engine = AVAudioEngine()
    private var observer: NSObjectProtocol?
    private let push: (UnsafeBufferPointer<Float>) -> Void

    /// Asks for the microphone if the device hasn't yet. `answer` comes on the main queue.
    static func authorize(_ answer: @escaping (Bool) -> Void) {
        AVCaptureDevice.requestAccess(for: .audio) { allowed in DispatchQueue.main.async { answer(allowed) } }
    }

    init(push: @escaping (UnsafeBufferPointer<Float>) -> Void) throws {
        self.push = push
        try start()
        // Another microphone was plugged in or chosen: record from that one.
        observer = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main) { [weak self] _ in
            guard let self else { return }
            self.engine.inputNode.removeTap(onBus: 0)
            try? self.start()
        }
    }

    private func start() throws {
        let input = engine.inputNode
        #if os(iOS)
        // The desktop's sound comes from this device's own speakers: keep it out of the microphone,
        // and as loud as it was.
        try? input.setVoiceProcessingEnabled(true)
        if #available(iOS 17.0, *) {
            input.voiceProcessingOtherAudioDuckingConfiguration = .init(enableAdvancedDucking: false, duckingLevel: .min)
        }
        #endif
        let from = input.outputFormat(forBus: 0)
        guard from.sampleRate > 0, from.channelCount > 0,
              let to = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: 48_000, channels: 1, interleaved: false),
              let converter = AVAudioConverter(from: from, to: to) else { throw MicrophoneError.missing }
        converter.downmix = true
        let push = push
        input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(from.sampleRate / 100), format: from) { sound, _ in
            Self.convert(sound, with: converter, to: to, push: push)
        }
        engine.prepare()
        do { try engine.start() } catch { input.removeTap(onBus: 0); throw error }
    }

    /// The converter keeps what is left of one piece for the next.
    static func convert(_ sound: AVAudioPCMBuffer, with converter: AVAudioConverter, to: AVAudioFormat, push: (UnsafeBufferPointer<Float>) -> Void) {
        let room = AVAudioFrameCount(Double(sound.frameLength) * to.sampleRate / sound.format.sampleRate) + 64
        guard let out = AVAudioPCMBuffer(pcmFormat: to, frameCapacity: room) else { return }
        var given = false
        converter.convert(to: out, error: nil) { _, status in
            if given { status.pointee = .noDataNow; return nil }
            given = true
            status.pointee = .haveData
            return sound
        }
        if out.frameLength > 0, let samples = out.floatChannelData?[0] { push(UnsafeBufferPointer(start: samples, count: Int(out.frameLength))) }
    }

    /// Whether it records. One that something else stopped, such as a phone call, is started again if it can be.
    func goesOn() -> Bool {
        if engine.isRunning { return true }
        engine.inputNode.removeTap(onBus: 0)
        return (try? start()) != nil
    }

    func stop() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
    }

    deinit { stop() }
}

enum MicrophoneError: LocalizedError {
    case missing, refused

    var errorDescription: String? {
        switch self {
        case .missing: "This device has no microphone."
        case .refused: "Streetlight may not use the microphone. Allow it in Settings, under Privacy & Security, Microphone."
        }
    }
}

/// The mark over the stream while the microphone is on.
struct MicrophoneMark: View {
    var body: some View {
        Label("Microphone on", systemImage: "mic.fill")
            .font(.system(size: 12, weight: .bold))
            .foregroundStyle(.white)
            .padding(.horizontal, 8).padding(.vertical, 4)
            .background(Color(red: 0.78, green: 0.16, blue: 0.16), in: RoundedRectangle(cornerRadius: 5))
            .padding(10)
            .allowsHitTesting(false)
    }
}
