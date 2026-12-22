package dev.streetlight.android

/**
 * The privacy screen (DESK-8): a KDE host's own monitors go dark while this device uses the desktop,
 * which is then on a monitor of its own. In the order the native bridge numbers them.
 */
enum class PrivacyScreen(val label: String) {
    OFF("Privacy screen: off"),
    BLANK("Privacy screen: turn the PC's monitors off"),
    BLOCK("Privacy screen: also block its keyboard and mouse"),
    ;

    companion object {
        const val CAPABILITY = 16
    }
}
