/// The privacy screen (DESK-8): a KDE host's own monitors go dark while this device uses the desktop,
/// which is then on a monitor of its own. The raw values are `sl_set_privacy_screen`'s.
enum PrivacyScreen: UInt8, CaseIterable, Identifiable {
    case off = 0, blank, block

    var id: UInt8 { rawValue }
    var label: String {
        switch self {
        case .off: "Off"
        case .blank: "Turn the PC’s monitors off"
        case .block: "Also block its keyboard and mouse"
        }
    }
}
