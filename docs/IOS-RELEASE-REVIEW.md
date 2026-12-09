# Streetlight iOS release review

This is the release handoff for `dev.streetlight.client`. A simulator Release build verifies the bundle and runtime startup, not distribution signing, provisioning, export classification, or App Store acceptance.

## Build and bundle

- Keep iPhone and iPad support, the existing bundle ID, and the iOS/iPadOS 17.0 deployment target. Select a new build number for each upload. Apple has separate upload SDK and deployment target requirements, which should be rechecked for the upload date. [Apple platform requirements](https://developer.apple.com/support/upcoming-requirements/) · [Upload builds](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds)
- The app includes an opaque 1024-pixel icon, a launch background, and a bundled `PrivacyInfo.xcprivacy`. The simulator Release check inspects these alongside the deployment target, Local Network usage description, Bonjour service, and executable platform. [App icon assets](https://developer.apple.com/documentation/xcode/configuring-your-app-icon) · [Launch screen validation](https://developer.apple.com/documentation/technotes/tn3208-preparing-your-apps-launch-screen-to-meet-app-store-requirements)
- Native IPv6 playback and mixed-address host names can be exercised without changing network settings. A separate IPv6-only DNS64/NAT64 network and physical Local Network permission tests are still needed before treating network compatibility as signed off. [Apple's IPv6 testing guidance](https://developer.apple.com/support/ipv6/)
- For distribution, build both XCFramework slices, archive for generic iOS using the approved development team's signing configuration, and validate the signed archive in Xcode. Keep signing keys and App Store Connect credentials out of the repository. Upload and Internal Testing are separate from External Testing and App Store submission. [Xcode distribution options](https://developer.apple.com/documentation/xcode/distributing-your-app-for-beta-testing-and-releases) · [TestFlight internal testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers)

## Privacy review

Streetlight does not use an analytics, advertising, account, or relay service operated by the developer. It discovers nearby Streetlight hosts when requested and connects to an address or host the user selects. A remembered desktop can retain the viewer's app-generated identity and its supplied viewer name alongside the local permission grants. Reset Pairing removes trust and changes the viewer identity on the Apple device. Use the desktop's paired-device controls to remove trust stored on that desktop.

Screen and audio playback, control events, and optional clipboard, chat, and file transfers use the authenticated connection to the selected desktop. The viewer only has file access granted through the system picker and its own container. Files chosen for a send go to that desktop; incoming files remain private to the viewer until saved. The desktop, a destination chosen in Files, or a destination chosen through the share sheet can have separate retention behavior.

Diagnostics are previewed locally with no automatic upload or fixed destination. The user may choose a destination that includes the developer. Confirm the developer's actual handling and retention of shared reports before answering App Store Connect's collection questions. The viewer has an offline notice in **Settings → Privacy**. Before App Store submission, publish the operator's policy and provide the same HTTPS URL in App Store Connect and the `STREETLIGHT_PRIVACY_POLICY_URL` build setting so it appears in the viewer. A checked-in manifest is not a substitute for that disclosure. [Apple's App Privacy Details](https://developer.apple.com/app-store/app-privacy-details/) · [App Review Guideline 5.1.1](https://developer.apple.com/app-store/review/guidelines/#privacy)

| Required-reason category | Shipped reason and use |
| --- | --- |
| File timestamp | `C617.1` for app-container file metadata, including staging. `3B52.1` for files and directories selected through the system picker. The transfer manifest includes names, sizes, and structure, but not source modification timestamps. |
| System boot time | `35F9.1` for playback and audio timing and elapsed time between in-app events. Transport timing uses durations since a process-local event, not wall-clock boot time or a device identifier. |
| User defaults | `CA92.1` for app-only preferences in the retained legacy UIKit viewer source. Recheck the Release binary when that bridge is removed. |

Recheck these entries against the final binary and any added dependencies. The current project has no analytics or tracking SDK. [Apple's required reasons](https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api) · [Third-party SDK requirements](https://developer.apple.com/support/third-party-SDK-requirements/)

## Encryption review

The viewer links Quinn, rustls, and ring for QUIC/TLS and separately uses ring AES-128-GCM for media datagrams. Device pairing uses SPAKE2 with the Ed25519 group and HMAC-SHA-256 to bind certificate fingerprints. The build is not limited to OS-provided encryption. Record the account owner's export determination in App Store Connect before distribution. The project deliberately leaves `ITSAppUsesNonExemptEncryption` unset until that determination is made. [Apple's export compliance overview](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance) · [Apple's documentation guide](https://developer.apple.com/help/app-store-connect/manage-app-information/determine-and-upload-app-encryption-documentation/)
