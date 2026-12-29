import AVFoundation
import StreetlightCore

/// Speaker layouts for the host's sound (GAME-9): stereo, 5.1 or 7.1, in WAVE order as the
/// stream carries them.
enum SpeakerLayout {
    /// The channels to ask a host for: what the sound output has, rounded down to stereo, 5.1 or
    /// 7.1. On a Mac, as Audio MIDI Setup configures it; on an iPad, what its route can take, as
    /// with HDMI.
    static func channelsToAsk() -> Int {
        #if os(iOS)
        let speakers = AVAudioSession.sharedInstance().maximumOutputNumberOfChannels
        #else
        // The node does not keep its engine alive.
        let engine = AVAudioEngine()
        let speakers = withExtendedLifetime(engine) { Int(engine.outputNode.outputFormat(forBus: 0).channelCount) }
        #endif
        return Int(sl_audio_channels_for_speakers(UInt32(max(0, speakers))))
    }

    /// Decodes the host's packets into buffers for an AVAudioPlayerNode, in `format`.
    final class Decoder {
        let format: AVAudioFormat
        let channels: Int
        private let decoder: OpaquePointer
        private var interleaved: [Float]

        init?(channels: Int) {
            guard let layout = SpeakerLayout.layout(channels), let decoder = sl_audio_decoder_new(UInt8(channels)) else { return nil }
            (self.format, self.channels, self.decoder) = (AVAudioFormat(standardFormatWithSampleRate: 48_000, channelLayout: layout), channels, decoder)
            interleaved = [Float](repeating: 0, count: 5760 * channels)
        }

        deinit { sl_audio_decoder_free(decoder) }

        /// One packet; an empty one conceals a lost packet. One call at a time.
        func decode(_ bytes: Data) -> AVAudioPCMBuffer? {
            let (decoder, channels) = (self.decoder, self.channels)
            let frames = bytes.withUnsafeBytes { packet in
                interleaved.withUnsafeMutableBufferPointer { pcm in
                    Int(sl_audio_decode(decoder, packet.bindMemory(to: UInt8.self).baseAddress, packet.count, pcm.baseAddress, pcm.count))
                }
            }
            guard frames > 0, let out = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames)),
                  let planes = out.floatChannelData else { return nil }
            out.frameLength = AVAudioFrameCount(frames)
            interleaved.withUnsafeBufferPointer { SpeakerLayout.deinterleave($0, frames: frames, channels: channels, into: planes) }
            return out
        }
    }

    /// Lets an engine's mixer feed every speaker of an output with more than two.
    static func connectOutput(of engine: AVAudioEngine) {
        let output = engine.outputNode.outputFormat(forBus: 0)
        if output.channelCount > 2 { engine.connect(engine.mainMixerNode, to: engine.outputNode, format: output) }
    }

    static func layout(_ channels: Int) -> AVAudioChannelLayout? {
        let tag: AudioChannelLayoutTag
        switch channels {
        case 2: tag = kAudioChannelLayoutTag_Stereo
        case 6: tag = kAudioChannelLayoutTag_WAVE_5_1_A  // L R C LFE Ls Rs
        case 8: tag = kAudioChannelLayoutTag_WAVE_7_1    // L R C LFE Rls Rrs Ls Rs
        default: return nil
        }
        return AVAudioChannelLayout(layoutTag: tag)
    }

    /// Spreads `frames` interleaved frames over one buffer per channel.
    static func deinterleave(_ interleaved: UnsafeBufferPointer<Float>, frames: Int, channels: Int,
                             into planes: UnsafePointer<UnsafeMutablePointer<Float>>) {
        for channel in 0..<channels {
            let plane = planes[channel]
            for frame in 0..<frames { plane[frame] = interleaved[frame * channels + channel] }
        }
    }
}
