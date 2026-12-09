import SwiftUI

struct ViewerPrivacy: View {
    @Environment(\.dismiss) private var dismiss

    private var policy: URL? {
        guard let value = Bundle.main.object(forInfoDictionaryKey: "StreetlightPrivacyPolicyURL") as? String,
              let url = URL(string: value), url.scheme == "https", url.host?.isEmpty == false,
              url.user == nil, url.password == nil else { return nil }
        return url
    }

    var body: some View {
        NavigationStack {
            List {
                Section("Connecting to a desktop") {
                    Text("Streetlight connects directly to the desktop you choose. It does not require a Streetlight account and does not send analytics or advertising data.")
                    Text("A remembered desktop can keep your viewer name and the identity your app created for pairing. Reset pairing in Settings to remove trust on this device. To remove trust on the desktop, revoke the viewer there.")
                }
                Section("Sharing during a session") {
                    Text("The desktop can send its screen and audio when allowed. Audio playback starts muted. Control, clipboard, chat, and file traffic stays between the connected devices. For file transfers, Streetlight uses the files or folders you choose.")
                }
                Section("Diagnostics") {
                    Text("A report stays on this device unless you choose to share it. You can review it and choose where it goes. Reports omit addresses, PINs, and desktop content.")
                }
                if let policy {
                    Section { Link("Read the privacy policy", destination: policy) }
                }
            }
            .navigationTitle("Privacy")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Done") { dismiss() } }
            }
        }
    }
}
