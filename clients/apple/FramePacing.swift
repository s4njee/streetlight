import AVFoundation
import QuartzCore

/// Whether frames show as soon as they can or as evenly as they can (GAME-8). The viewer keeps the
/// choice.
enum FramePacing: String, CaseIterable, Identifiable {
    case latency, smooth

    var id: Self { self }
    var label: String { self == .latency ? "Lowest latency" : "Smoothest" }

    static var kept: FramePacing {
        get { UserDefaults.standard.string(forKey: "framePacing").flatMap(FramePacing.init) ?? .latency }
        set { UserDefaults.standard.set(newValue.rawValue, forKey: "framePacing") }
    }

    /// Has the layer show `sample` that long from now, on the host clock its layer goes by, instead
    /// of as soon as it's decoded.
    static func timing(wait: UInt64) -> CMSampleTimingInfo {
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        return CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: now + CMTime(value: Int64(wait), timescale: 1_000_000),
                                  decodeTimeStamp: .invalid)
    }

    /// The refresh rate to ask a variable-refresh screen for: its highest for the lowest latency,
    /// and otherwise the highest one that shows each frame for the same time.
    func refreshRate(fps: Int, highest: Int) -> Float {
        guard self == .smooth, fps > 0, highest >= fps else { return Float(highest) }
        return Float(highest / fps * fps)
    }
}

/// Keeps a variable-refresh screen at a rate that suits the stream while it shows.
final class RefreshRate: NSObject {
    private var link: CADisplayLink?

    /// `make` makes a link that calls the given target and selector.
    func ask(for rate: Float, make: (Any, Selector) -> CADisplayLink?) {
        stop()
        link = make(self, #selector(tick))
        link?.preferredFrameRateRange = CAFrameRateRange(minimum: min(rate, 30), maximum: rate, preferred: rate)
        link?.add(to: .main, forMode: .common)
    }

    func stop() { link?.invalidate(); link = nil }

    @objc private func tick() {}
}
