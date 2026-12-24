import SwiftUI

/// How the stream does, in the words and numbers every viewer shows (UX-3).
struct StreamHealth: Decodable, Equatable {
    var lines: [String] = []
    var problem: String?
}

struct StreamHealthOverlay: View {
    let health: StreamHealth

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(Array(health.lines.enumerated()), id: \.offset) { Text($0.element) }
            if let problem = health.problem {
                Text(problem).fontWeight(.semibold).fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("streamProblem")
            }
        }
        .font(.system(size: 12).monospacedDigit())
        .foregroundStyle(.white)
        .padding(9)
        .background(.black.opacity(0.72), in: RoundedRectangle(cornerRadius: 6))
        .frame(maxWidth: 340, alignment: .leading)
        .allowsHitTesting(false)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("streamHealth")
    }
}
