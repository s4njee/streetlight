import XCTest

final class ViewerSmoke: XCTestCase {
    @MainActor func testDevelopmentLaunchPrefillsTheExactPortWithoutConnecting() {
        let app = XCUIApplication()
        app.launchArguments = ["--prefill-host", "192.0.2.40:48984"]
        app.launch()
        let field = app.textFields["hostAddress"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        XCTAssertEqual(field.value as? String, "192.0.2.40:48984")
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
    }

    @MainActor func testManualPickerAndMalformedAddress() {
        let app = XCUIApplication()
        app.launch()
        let field = app.textFields["hostAddress"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        field.tap()
        field.typeText("host:99999")
        app.buttons["connectHost"].tap()
        XCTAssertTrue(app.staticTexts["connectionIssue"].waitForExistence(timeout: 5))
    }

    @MainActor func testHostPickerRemainsUsableInLandscape() {
        XCUIDevice.shared.orientation = .portrait
        defer { XCUIDevice.shared.orientation = .portrait }
        let app = XCUIApplication()
        app.launch()
        XCTAssertTrue(app.textFields["hostAddress"].waitForExistence(timeout: 8))
        XCUIDevice.shared.orientation = .landscapeLeft
        let landscape = NSPredicate { _, _ in app.frame.width > app.frame.height }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: landscape, object: nil)], timeout: 7), .completed)
        XCTAssertTrue(app.textFields["hostAddress"].exists)
        XCTAssertTrue(app.buttons["connectHost"].isHittable)
    }

    @MainActor func testSessionControlsAtAccessibilityTextSize() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["STREETLIGHT_TEST_ACCESSIBILITY_TEXT"] == "1",
              let route = environment["STREETLIGHT_TEST_HOST"] else {
            throw XCTSkip("Run on a simulator configured for the largest accessibility text size.")
        }
        XCUIDevice.shared.orientation = .portrait
        defer { XCUIDevice.shared.orientation = .portrait }
        let app = XCUIApplication()
        app.launchArguments = ["--prefill-host", route]
        let address = try pairFixture(app)
        let connected = app.staticTexts["sessionStatus"]
        let control = app.staticTexts["controlMode"]
        let disconnect = app.buttons["endSession"]
        let details = app.buttons["streamDetails"]
        let enter = app.buttons["Fullscreen"]
        XCTAssertTrue(connected.waitForExistence(timeout: 10))
        XCTAssertEqual(connected.label, "Connected")
        XCTAssertEqual(control.label, "View only")
        for item in [connected, control, disconnect, details, enter] {
            XCTAssertTrue(item.isHittable, "\(item.identifier) should be reachable in portrait")
        }
        details.tap()
        let frames = app.staticTexts["presentedFrames"]
        XCTAssertTrue(frames.waitForExistence(timeout: 8))
        XCTAssertTrue(details.isHittable)
        XCTAssertTrue(disconnect.isHittable)
        details.tap()

        XCUIDevice.shared.orientation = .landscapeLeft
        let landscape = NSPredicate { _, _ in app.frame.width > app.frame.height }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: landscape, object: nil)], timeout: 7), .completed)
        for item in [connected, control, disconnect, details, enter] {
            XCTAssertTrue(item.isHittable, "\(item.identifier) should be reachable in landscape")
        }
        enter.tap()
        let exit = app.buttons["Exit fullscreen"]
        XCTAssertTrue(exit.waitForExistence(timeout: 4))
        XCTAssertTrue(exit.isHittable)
        exit.tap()
        XCTAssertTrue(disconnect.isHittable)
        disconnect.tap()
        XCTAssertTrue(app.textFields["hostAddress"].waitForExistence(timeout: 6))
        XCUIDevice.shared.orientation = .portrait
        let portrait = NSPredicate { _, _ in app.frame.height > app.frame.width }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: portrait, object: nil)], timeout: 7), .completed)
        let saved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", address)).firstMatch
        for _ in 0..<4 {
            if saved.isHittable { break }
            app.swipeUp()
        }
        XCTAssertTrue(saved.isHittable, "The newly saved desktop should remain reachable at the largest size")
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CLIPPING_AUDIT"] == "1" {
            try app.performAccessibilityAudit(for: .textClipped)
        }
    }

    @MainActor func testHostPickerAccessibilityAudit() throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_TEST_ACCESSIBILITY_AUDIT"] == "1" else {
            throw XCTSkip("Opt in to the platform accessibility audit on a disposable simulator.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--prefill-host", "192.0.2.40:48984"]
        app.launch()
        XCTAssertTrue(app.buttons["connectHost"].waitForExistence(timeout: 8))
        XCTAssertEqual(app.textFields["hostAddress"].value as? String, "192.0.2.40:48984")
        try app.performAccessibilityAudit(for: [.sufficientElementDescription, .hitRegion, .contrast])
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CLIPPING_AUDIT"] == "1" {
            try app.performAccessibilityAudit(for: .textClipped)
        }
    }

    @MainActor func testFixtureLegacyUpgradeRetainsTrustAndResetRemovesIt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard env["STREETLIGHT_TEST_UPGRADE"] == "1", let address = env["STREETLIGHT_TEST_HOST"] else {
            throw XCTSkip("Run the simulator upgrade harness with the legacy WebKit build.")
        }
        let app = XCUIApplication(bundleIdentifier: "dev.streetlight.client")
        try await upgradeCheckpoint("legacy")
        XCUIDevice.shared.orientation = .landscapeLeft
        defer { XCUIDevice.shared.orientation = .portrait }
        app.activate()
        let field = app.textFields.firstMatch
        guard field.waitForExistence(timeout: 12),
              (field.placeholderValue ?? "").hasPrefix("Host address (e.g.") else {
            XCTFail("The installed legacy viewer did not expose its legacy host picker.")
            return
        }
        // Legacy WKWebView can move focus when its discovery list finishes.
        field.tap()
        field.tap()
        app.typeText(address)
        app.buttons["Connect"].tap()
        let oldPIN = app.staticTexts.matching(NSPredicate(format: "label MATCHES %@", "[0-9]{4}")).firstMatch
        guard oldPIN.waitForExistence(timeout: 10) else {
            XCTFail("The legacy viewer did not open PIN approval.")
            return
        }
        try oldPIN.label.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-approve"),
                               atomically: true, encoding: .utf8)
        XCTAssertTrue(app.buttons["Disconnect"].waitForExistence(timeout: 10))
        app.buttons["Disconnect"].tap()
        app.terminate()

        try await upgradeCheckpoint("native")
        XCUIDevice.shared.orientation = .portrait
        app.launch()
        let saved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", address)).firstMatch
        XCTAssertTrue(saved.waitForExistence(timeout: 10))
        XCTAssertFalse(app.webViews.firstMatch.exists)
        saved.tap()
        verifyVideo(app)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        app.buttons["endSession"].tap()
        XCTAssertTrue(saved.waitForExistence(timeout: 6))
        try await upgradeCheckpoint("retained")

        app.buttons["Settings"].firstMatch.tap()
        app.buttons["Reset pairing…"].tap()
        app.buttons["Reset pairing"].tap()
        let removed = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in !saved.exists }, object: nil)
        XCTAssertEqual(XCTWaiter.wait(for: [removed], timeout: 6), .completed)
        try await upgradeCheckpoint("reset")

        let newField = app.textFields["hostAddress"]
        XCTAssertTrue(newField.waitForExistence(timeout: 6))
        if (newField.value as? String) != address {
            newField.tap()
            newField.typeText(address)
        }
        app.buttons["connectHost"].tap()
        let newPIN = app.staticTexts["pairingPIN"]
        XCTAssertTrue(newPIN.waitForExistence(timeout: 8))
        let code = newPIN.label.filter(\.isNumber)
        XCTAssertEqual(code.count, 4)
        try code.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-approve"),
                       atomically: true, encoding: .utf8)
        verifyVideo(app)
        app.buttons["endSession"].tap()
        XCTAssertTrue(saved.waitForExistence(timeout: 6))
        app.terminate()
        try await upgradeCheckpoint("reinstall")
        app.launch()
        XCTAssertTrue(app.textFields["hostAddress"].waitForExistence(timeout: 8))
        XCTAssertFalse(saved.exists)
    }

    private func upgradeCheckpoint(_ name: String) async throws {
        try await labCheckpoint("upgrade", name)
    }

    private func labCheckpoint(_ lab: String, _ name: String) async throws {
        let tmp = FileManager.default.temporaryDirectory
        try Data().write(to: tmp.appendingPathComponent("streetlight-\(lab)-\(name)"), options: .atomic)
        let ready = tmp.appendingPathComponent("streetlight-\(lab)-ready")
        for _ in 0..<150 {
            if FileManager.default.fileExists(atPath: ready.path) {
                try FileManager.default.removeItem(at: ready)
                return
            }
            try await Task.sleep(for: .milliseconds(150))
        }
        throw NSError(domain: "StreetlightLabHarness", code: 1,
                      userInfo: [NSLocalizedDescriptionKey: "No response at \(lab)/\(name)."])
    }

    @MainActor func testFixtureBackgroundAndHostStopRequireManualResume() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let stopMessage = env["STREETLIGHT_TEST_HOST_STOP_REASON"],
              let address = env["STREETLIGHT_TEST_HOST"] else {
            throw XCTSkip("Use the isolated lifecycle lab.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--prefill-host", address]
        app.launch()
        let connect = app.buttons["connectHost"]
        let pin = app.staticTexts["pairingPIN"]
        let session = app.staticTexts["sessionStatus"]
        let saved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", address)).firstMatch
        let verifyPlaybackAudio = env["STREETLIGHT_TEST_LIFECYCLE_AUDIO"] == "1"
        func openPIN() {
            XCTAssertTrue(connect.waitForExistence(timeout: 8))
            let field = app.textFields["hostAddress"]
            if (field.value as? String) != address {
                field.tap()
                field.typeText(address)
            }
            connect.tap()
            XCTAssertTrue(pin.waitForExistence(timeout: 8))
        }
        func goHome() {
            XCUIDevice.shared.press(.home)
            let backgrounded = NSPredicate { _, _ in
                app.state == .runningBackground || app.state == .runningBackgroundSuspended
            }
            XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: backgrounded, object: nil)], timeout: 8),
                           .completed)
        }
        func expectNoAutomaticConnection(seconds: TimeInterval) {
            let active = NSPredicate { _, _ in session.exists || pin.exists || app.buttons["endSession"].exists }
            let wait = XCTNSPredicateExpectation(predicate: active, object: nil)
            wait.isInverted = true
            XCTAssertEqual(XCTWaiter.wait(for: [wait], timeout: seconds), .completed)
        }

        openPIN()
        try await labCheckpoint("lifecycle", "pending")
        goHome()
        try await labCheckpoint("lifecycle", "cancelled")
        app.activate()
        XCTAssertTrue(connect.waitForExistence(timeout: 6))
        expectNoAutomaticConnection(seconds: 2)
        openPIN()
        let code = pin.label.filter(\.isNumber)
        XCTAssertEqual(code.count, 4)
        try code.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-approve"),
                       atomically: true, encoding: .utf8)
        verifyVideo(app)
        if verifyPlaybackAudio {
            let audio = app.staticTexts["audioStatus"]
            XCTAssertEqual(audio.label, "Audio muted")
            app.buttons["audioToggle"].tap()
            let playing = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Audio playing"), object: audio)
            XCTAssertEqual(XCTWaiter.wait(for: [playing], timeout: 10), .completed)
        }
        try await verifySustainedPlayback(app, seconds: 5)
        try await labCheckpoint("lifecycle", "viewing")
        goHome()
        try await labCheckpoint("lifecycle", "backgrounded")
        app.activate()
        XCTAssertTrue(saved.waitForExistence(timeout: 8))
        expectNoAutomaticConnection(seconds: 3)
        try await labCheckpoint("lifecycle", "foregrounded")

        saved.tap()
        verifyVideo(app)
        if verifyPlaybackAudio { XCTAssertEqual(app.staticTexts["audioStatus"].label, "Audio muted") }
        try await labCheckpoint("lifecycle", "stop")
        let error = app.staticTexts["connectionIssue"]
        XCTAssertTrue(error.waitForExistence(timeout: 8))
        XCTAssertTrue(error.label.contains(stopMessage), error.label)
        try await labCheckpoint("lifecycle", "reopen")
        expectNoAutomaticConnection(seconds: 9)
        try await labCheckpoint("lifecycle", "idle")

        XCTAssertTrue(saved.waitForExistence(timeout: 5))
        saved.tap()
        verifyVideo(app)
        XCTAssertFalse(pin.exists)
        app.buttons["endSession"].tap()
        try await labCheckpoint("lifecycle", "ended")
    }

    @MainActor func testReleaseViewerIgnoresDebugPrefillAndShowsBuildInDiagnostics() throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_TEST_RELEASE"] == "1" else {
            throw XCTSkip("Run this check with the Release configuration.")
        }
        let app = XCUIApplication()
        let route = "192.0.2.40:48984"
        app.launchArguments = ["--prefill-host", route]
        app.launch()
        let field = app.textFields["hostAddress"]
        XCTAssertTrue(field.waitForExistence(timeout: 8))
        XCTAssertNotEqual(field.value as? String, route)
        XCTAssertFalse(app.buttons["connectHost"].isEnabled, "Release must not process a debug prefill")
        app.buttons["Settings"].firstMatch.tap()
        app.buttons["Preview diagnostics"].tap()
        let report = app.staticTexts["diagnosticText"]
        XCTAssertTrue(report.waitForExistence(timeout: 8))
        let fields = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(report.label.utf8)) as? [String: Any])
        let version = try XCTUnwrap(fields["appVersion"] as? String)
        let build = try XCTUnwrap(fields["build"] as? String)
        XCTAssertFalse(version.isEmpty || version == "Unknown")
        XCTAssertFalse(build.isEmpty || build == "Unknown")
        XCTAssertFalse(report.label.contains(route))
        app.buttons["Done"].tap()
        app.buttons["Settings"].firstMatch.tap()
        app.buttons["Privacy"].tap()
        XCTAssertTrue(app.staticTexts["Connecting to a desktop"].waitForExistence(timeout: 8))
        XCTAssertTrue(app.buttons["Done"].exists)
    }

    @MainActor func testFixtureHighMotionAndStandardPlayback() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let mode = env["STREETLIGHT_TEST_MOTION"], ["healthy", "fallback"].contains(mode),
              let route = env["STREETLIGHT_TEST_HOST"] else {
            throw XCTSkip("Use the isolated high-motion lab.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--test-high-motion", "--prefill-host", route]
        _ = try pairFixture(app)
        verifyVideo(app)
        let format = app.staticTexts["negotiatedVideoFormat"]
        let standard = "H.264 SDR · 1280×720 · 30 fps negotiated"
        let highMotion = "H.264 SDR · 1920×1080 · 60 fps negotiated"
        XCTAssertEqual(format.label, standard)
        func chooseOtherMode() {
            app.buttons["pictureMenu"].tap()
            let toggle = app.buttons["motionMode"]
            XCTAssertTrue(toggle.waitForExistence(timeout: 8))
            toggle.tap()
        }
        func waitForFormat(_ value: String) {
            let target = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", value), object: format)
            XCTAssertEqual(XCTWaiter.wait(for: [target], timeout: 14), .completed)
        }
        chooseOtherMode()
        waitForFormat(highMotion)
        if mode == "fallback" {
            let note = app.staticTexts["motionNotice"]
            XCTAssertTrue(note.waitForExistence(timeout: 15))
            XCTAssertTrue(note.label.contains("Switched to standard playback"))
        } else {
            verifyVideo(app, detailsAlreadyShown: true)
            let seconds = Int(env["STREETLIGHT_TEST_MOTION_SECONDS"] ?? "") ?? 30
            try await verifySustainedPlayback(app, seconds: seconds, minimumFPS: 55)
            app.buttons["Preview diagnostics"].tap()
            let report = app.staticTexts["diagnosticText"]
            XCTAssertTrue(report.waitForExistence(timeout: 8))
            let fields = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(report.label.utf8)) as? [String: Any])
            let timing = try XCTUnwrap(fields["timing"] as? [String: Any])
            let delivered = try XCTUnwrap(timing["framesDeliveredForDecode"] as? Int)
            let presented = try XCTUnwrap(timing["framesPresented"] as? Int)
            let gap = try XCTUnwrap(timing["maxVideoDeliveryGapMS"] as? Double)
            let thermal = try XCTUnwrap(fields["thermalState"] as? String)
            XCTAssertGreaterThan(delivered, 0)
            XCTAssertGreaterThan(presented, 0)
            print("Higher-motion metrics: delivered=\(delivered) presented=\(presented) maxDeliveryGapMs=\(gap) thermal=\(thermal)")
            app.buttons["Done"].tap()
            chooseOtherMode()
        }
        waitForFormat(standard)
        verifyVideo(app, detailsAlreadyShown: true)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        app.buttons["endSession"].tap()
    }

    @MainActor func testDiagnosticsShowsPreviewBeforeSharing() {
        let app = XCUIApplication()
        app.launch()
        app.buttons["Settings"].firstMatch.tap()
        app.buttons["Preview diagnostics"].tap()
        XCTAssertTrue(app.staticTexts["diagnosticText"].waitForExistence(timeout: 8))
        XCTAssertTrue(app.buttons["Share report"].exists)
        app.buttons["Done"].tap()
        XCTAssertTrue(app.textFields["hostAddress"].exists)
    }

    @MainActor func testFindsTheAdvertisedDesktopWithItsPort() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let name = environment["STREETLIGHT_TEST_DISCOVERY_NAME"],
              let port = environment["STREETLIGHT_TEST_DISCOVERY_PORT"] else {
            throw XCTSkip("Set a dedicated Bonjour fixture name and port.")
        }
        let app = XCUIApplication()
        app.launch()
        app.buttons["Find nearby desktops"].tap()
        let discovered = app.buttons.matching(NSPredicate(format: "label CONTAINS %@ AND label CONTAINS %@",
                                                          name, ":\(port)")).firstMatch
        XCTAssertTrue(discovered.waitForExistence(timeout: 18))
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
    }

    // Integration opt-in. Run against an isolated host with a control grant to
    // ensure this viewer remains view-only regardless of the host's grants.
    @MainActor func testFixturePairAndPinnedReconnect() async throws {
        let app = XCUIApplication()
        let address = try pairFixture(app)
        verifyVideo(app)
        if let raw = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_SECONDS"],
           let seconds = Int(raw), (1...1800).contains(seconds) {
            try await verifySustainedPlayback(app, seconds: seconds)
        }
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CONTROL_DROP"] == "1" {
            try verifyControlPathRecovery(app)
        }
        app.buttons["endSession"].tap()

        let saved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", address)).firstMatch
        XCTAssertTrue(saved.waitForExistence(timeout: 10))
        saved.press(forDuration: 0.9)
        app.buttons["Edit saved desktop"].tap()
        let alias = app.textFields["profileAlias"]
        XCTAssertTrue(alias.waitForExistence(timeout: 6))
        alias.tap()
        alias.typeText("Paired lab")
        app.buttons["Save"].tap()
        let renamed = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Paired lab")).firstMatch
        XCTAssertTrue(renamed.waitForExistence(timeout: 6))
        renamed.tap()
        verifyVideo(app)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        app.buttons["endSession"].tap()
    }

    @MainActor private func verifyExplicitControl(_ app: XCUIApplication) {
        let mode = app.staticTexts["controlMode"]
        XCTAssertEqual(mode.label, "View only")
        app.buttons["controlToggle"].tap()
        XCTAssertEqual(mode.label, "Controlling")
        app.buttons["remoteEscape"].tap()
        app.buttons["remoteModifier42"].tap()
        app.buttons["Preview diagnostics"].tap()
        XCTAssertTrue(app.staticTexts["diagnosticText"].waitForExistence(timeout: 5))
        app.buttons["Done"].tap()
        XCTAssertEqual(mode.label, "View only")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.42)).tap()
    }
    @MainActor func testFixtureStartsMutedAndAudioDoesNotInterruptVideo() throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_TEST_AUDIO"] == "1" else {
            throw XCTSkip("Enable audio testing for the synthetic stereo fixture.")
        }
        let app = XCUIApplication()
        _ = try pairFixture(app)
        verifyVideo(app)
        verifyAudio(app)
        app.buttons["endSession"].tap()
    }

    @MainActor func testFixtureHEVCStartsOrFallsBackToH264() throws {
        guard let scenario = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_HEVC"],
              ["healthy", "broken", "main10"].contains(scenario) else {
            throw XCTSkip("Use the isolated codec fixture with healthy, broken, or Main 10 media.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--test-hevc"]
        _ = try pairFixture(app)
        verifyVideo(app)
        let format = app.staticTexts["negotiatedVideoFormat"]
        XCTAssertTrue(format.label.hasPrefix("H.264 SDR"))

        app.buttons["pictureMenu"].tap()
        app.buttons["changeVideoCodec"].tap()
        if scenario == "healthy" {
            let started = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label BEGINSWITH %@", "HEVC SDR"), object: format)
            XCTAssertEqual(XCTWaiter.wait(for: [started], timeout: 10), .completed)
            verifyVideo(app, detailsAlreadyShown: true)
            XCTAssertFalse(app.staticTexts["codecNotice"].exists)
            app.buttons["pictureMenu"].tap()
            app.buttons["changeVideoCodec"].tap()
        } else {
            let notice = app.staticTexts["codecNotice"]
            XCTAssertTrue(notice.waitForExistence(timeout: 15))
            XCTAssertTrue(notice.label.contains(scenario == "main10" ? "picture format is unsupported" : "No usable HEVC picture"))
        }
        let h264 = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label BEGINSWITH %@", "H.264 SDR"), object: format)
        XCTAssertEqual(XCTWaiter.wait(for: [h264], timeout: 12), .completed)
        verifyVideo(app, detailsAlreadyShown: true)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        app.buttons["endSession"].tap()
    }

    @MainActor func testFixtureClipboardRequiresExplicitActions() async throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CLIPBOARD"] == "1" else {
            throw XCTSkip("Enable clipboard testing with the isolated text fixture.")
        }
        let app = XCUIApplication()
        _ = try pairFixture(app)
        verifyVideo(app)
        app.buttons["desktopClipboard"].tap()
        let copy = app.buttons["Copy desktop text"]
        XCTAssertTrue(copy.waitForExistence(timeout: 5))
        copy.tap()
        let status = app.staticTexts["clipboardResult"]
        XCTAssertTrue(status.waitForExistence(timeout: 6))
        XCTAssertEqual(status.label, "Copied desktop text.")
        try await synchronizeClipboard(request: "copied", response: "checked")

        let paste = app.buttons["pasteToDesktop"].firstMatch
        XCTAssertTrue(paste.waitForExistence(timeout: 5))
        paste.tap()
        let wrote = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Sent text to the desktop clipboard."),
                                              object: status)
        guard XCTWaiter.wait(for: [wrote], timeout: 7) == .completed else {
            XCTFail(status.exists ? status.label : "The paste action did not return a status.")
            return
        }
        try await synchronizeClipboard(request: "sent", response: "revoked")
        if copy.exists {
            copy.tap()
        }
        let denied = NSPredicate { _, _ in
            app.staticTexts["clipboardDenied"].exists || status.label == "Clipboard transfer did not complete."
        }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: denied, object: nil)], timeout: 6), .completed)
        app.buttons["Done"].tap()
        XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        app.buttons["endSession"].tap()
    }

    @MainActor func testTemporaryGuestChatFollowsTheSeparateGrant() throws {
        guard let grant = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CHAT"], ["guest-chat", "guest-no-chat"].contains(grant) else {
            throw XCTSkip("Use the isolated guest chat fixture.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--test-\(grant)"]
        _ = try pairFixture(app)
        verifyVideo(app)
        XCTAssertFalse(app.buttons["controlToggle"].exists)
        let chat = app.buttons["openChat"]
        if grant == "guest-no-chat" {
            XCTAssertFalse(chat.exists)
            app.buttons["endSession"].tap()
            return
        }

        XCTAssertTrue(chat.exists)
        chat.tap()
        let greeting = app.staticTexts["chatMessage1"]
        XCTAssertTrue(greeting.waitForExistence(timeout: 8))
        XCTAssertTrue(greeting.label.contains("こんにちは"))
        XCTAssertFalse(app.keyboards.firstMatch.exists)
        let draft = app.descendants(matching: .any).matching(identifier: "chatDraft").firstMatch
        XCTAssertTrue(draft.exists)
        XCTAssertFalse(app.buttons["sendChat"].isEnabled)
        draft.tap()
        draft.typeText("Hello from the simulator!")
        app.buttons["sendChat"].tap()
        let reply = app.staticTexts["chatMessage3"]
        XCTAssertTrue(reply.waitForExistence(timeout: 9))

        let signal = FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-chat-revoke")
        try Data().write(to: signal, options: .atomic)
        XCTAssertTrue(app.staticTexts["Chat is closed"].waitForExistence(timeout: 10))
        XCTAssertFalse(greeting.exists)
        XCTAssertFalse(reply.exists)
        XCTAssertFalse(draft.exists)
        app.buttons["Done"].tap()
        XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        app.buttons["endSession"].tap()

        _ = try pairFixture(app)
        verifyVideo(app)
        chat.tap()
        XCTAssertTrue(greeting.waitForExistence(timeout: 8))
        XCTAssertFalse(app.staticTexts["chatMessage2"].exists)
        XCTAssertFalse(reply.exists)
        app.buttons["Done"].tap()
        app.buttons["endSession"].tap()
    }

    @MainActor func testFixtureFileTransferUsesScopedStaging() async throws {
        guard let mode = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_FILES"], ["roundtrip", "revoke", "cancel"].contains(mode) else {
            throw XCTSkip("Use the isolated file transfer fixture.")
        }
        let app = XCUIApplication()
        app.launchArguments = ["--test-file-lab"]
        let environment = ProcessInfo.processInfo.environment
        let productionFiles = environment["STREETLIGHT_TEST_NATIVE_MAC_FILES"] == "1" ||
            environment["STREETLIGHT_TEST_LINUX_FILES"] == "1"
        let address = try pairFixture(app)
        verifyVideo(app)
        if productionFiles {
            XCTAssertFalse(app.buttons["openFileExchange"].exists)
            try await prepareFileLab(request: "grant", response: "granted")
            XCTAssertFalse(app.buttons["openFileExchange"].exists)
            app.buttons["endSession"].tap()
            let saved = app.buttons.matching(NSPredicate(format: "label CONTAINS %@", address)).firstMatch
            XCTAssertTrue(saved.waitForExistence(timeout: 10))
            saved.tap()
            verifyVideo(app)
            XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        }
        let frames = app.staticTexts["presentedFrames"]
        let before = Self.presentedCount(frames.label)
        try await prepareFileLab()
        app.buttons["openFileExchange"].tap()
        let status = app.staticTexts["fileTransferStatus"]
        func expect(_ message: String, timeout: TimeInterval = 12) {
            let done = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", message), object: status)
            XCTAssertEqual(XCTWaiter.wait(for: [done], timeout: timeout), .completed, status.exists ? status.label : "No status")
        }

        if mode == "roundtrip" || mode == "cancel" {
            if mode == "roundtrip" {
                app.buttons["chooseSendFile"].tap()
                let cancelPicker = app.buttons["Cancel"].firstMatch
                XCTAssertTrue(cancelPicker.waitForExistence(timeout: 8))
                cancelPicker.tap()
            }
            app.buttons["labSendFile"].tap()
            if mode == "cancel" {
                XCTAssertTrue(app.staticTexts["Waiting for desktop approval"].waitForExistence(timeout: 8))
                app.buttons["cancelFileTransfer"].tap()
                expect("Transfer cancelled.")
            } else {
                expect("Item sent to the desktop.")
            }
        }

        if mode != "cancel" {
            app.buttons["checkFileOffer"].tap()
            let receive = app.buttons["receiveOfferedFile"]
            XCTAssertTrue(receive.waitForExistence(timeout: 7))
            receive.tap()
            if mode == "revoke" {
                expect("The desktop no longer allows this transfer.")
                XCTAssertFalse(app.buttons["chooseSaveFolder"].exists)
                if productionFiles {
                    let remaining = NSPredicate { _, _ in
                        !receive.exists && !app.buttons["checkFileOffer"].exists && app.buttons["chooseSendFile"].exists
                    }
                    XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: remaining, object: nil)], timeout: 6), .completed)
                }
            } else {
                expect("Download complete. Choose where to save it.")
                app.buttons["chooseSaveFolder"].tap()
                let cancelPicker = app.buttons["Cancel"].firstMatch
                XCTAssertTrue(cancelPicker.waitForExistence(timeout: 8))
                cancelPicker.tap()
                app.buttons["labSaveFile"].tap()
                expect("An item with this name already exists. Nothing was replaced.")
                app.buttons["useFileCopyName"].tap()
                app.buttons["labSaveFile"].tap()
                expect("Saved to Files.")
            }
        }
        app.buttons["Done"].tap()
        XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        XCTAssertEqual(app.staticTexts["decodeErrors"].label, "0 decoder errors")
        XCTAssertGreaterThan(Self.presentedCount(frames.label), before)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        app.buttons["endSession"].tap()
    }

    private func prepareFileLab(request: String = "setup", response: String = "ready") async throws {
        let directory = FileManager.default.temporaryDirectory
        try Data().write(to: directory.appendingPathComponent("streetlight-files-\(request)"), options: .atomic)
        let ready = directory.appendingPathComponent("streetlight-files-\(response)")
        for _ in 0..<100 {
            if FileManager.default.fileExists(atPath: ready.path) {
                try FileManager.default.removeItem(at: ready)
                return
            }
            try await Task.sleep(for: .milliseconds(150))
        }
        XCTFail("The file fixture did not answer \(request).")
    }

    private func synchronizeClipboard(request: String, response: String) async throws {
        let directory = FileManager.default.temporaryDirectory
        try Data().write(to: directory.appendingPathComponent("streetlight-clipboard-\(request)"), options: .atomic)
        let ready = directory.appendingPathComponent("streetlight-clipboard-\(response)")
        for _ in 0..<80 {
            if FileManager.default.fileExists(atPath: ready.path) {
                try FileManager.default.removeItem(at: ready)
                return
            }
            try await Task.sleep(for: .milliseconds(150))
        }
        XCTFail("The clipboard fixture harness did not answer \(request).")
    }

    @MainActor func testFixtureSelectsDisplaysAndChangesBitrateLive() throws {
        guard ProcessInfo.processInfo.environment["STREETLIGHT_TEST_DISPLAYS"] == "1" else {
            throw XCTSkip("Enable display testing for a multiple-display fixture.")
        }
        let app = XCUIApplication()
        _ = try pairFixture(app)
        verifyVideo(app)
        let frames = app.staticTexts["presentedFrames"]
        let initial = Self.presentedCount(frames.label)
        app.buttons["pictureMenu"].tap()
        let quality = app.buttons["Picture quality"].firstMatch
        if quality.exists { quality.tap() }
        app.buttons["Economy"].tap()
        let rate = app.staticTexts["pictureBitrate"]
        XCTAssertTrue(rate.label.filter(\.isNumber).contains("2500"))
        XCTAssertGreaterThanOrEqual(Self.presentedCount(frames.label), initial)
        app.buttons["pictureMenu"].tap()
        let displays = app.buttons["Display"].firstMatch
        if displays.exists { displays.tap() }
        app.buttons["All displays"].tap()
        verifyVideo(app, detailsAlreadyShown: true)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_CONTROL"] == "1" {
            verifyExplicitControl(app)
        }
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_TOUCH"] == "1" {
            app.buttons["pictureMenu"].tap()
            let modes = app.buttons["Input mode"].firstMatch
            if modes.exists { modes.tap() }
            app.buttons["Direct touch"].tap()
            XCTAssertTrue(app.images["directTouchSelected"].waitForExistence(timeout: 4))
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.35, dy: 0.45)).tap()
            app.buttons["controlToggle"].tap()
            XCTAssertEqual(app.staticTexts["controlMode"].label, "Controlling")
            app.coordinate(withNormalizedOffset: CGVector(dx: 0.35, dy: 0.45)).tap()
            app.buttons["controlToggle"].tap()
            XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        }
        if ProcessInfo.processInfo.environment["STREETLIGHT_TEST_ROTATION"] == "1" {
            verifyViewportRotation(app)
        }
        app.buttons["endSession"].tap()
    }

    @MainActor private func verifyViewportRotation(_ app: XCUIApplication) {
        defer { XCUIDevice.shared.orientation = .portrait }
        let frames = app.staticTexts["presentedFrames"]
        let before = Self.presentedCount(frames.label)
        app.buttons["Fullscreen"].tap()
        XCTAssertTrue(app.buttons["Exit fullscreen"].exists)
        XCUIDevice.shared.orientation = .landscapeLeft
        let landscape = NSPredicate { _, _ in app.frame.width > app.frame.height }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: landscape, object: nil)], timeout: 7), .completed)
        app.buttons["Exit fullscreen"].tap()
        XCTAssertTrue(app.buttons["endSession"].isHittable)
        XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        XCTAssertEqual(app.staticTexts["decodeErrors"].label, "0 decoder errors")
        let continued = NSPredicate { _, _ in Self.presentedCount(frames.label) > before }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: continued, object: nil)], timeout: 7), .completed)
    }

    @MainActor private func pairFixture(_ app: XCUIApplication) throws -> String {
        guard let address = ProcessInfo.processInfo.environment["STREETLIGHT_TEST_HOST"], !address.isEmpty else {
            throw XCTSkip("Set STREETLIGHT_TEST_HOST for the isolated fixture.")
        }
        app.launch()
        let field = app.textFields["hostAddress"]
        XCTAssertTrue(field.waitForExistence(timeout: 10))
        if (field.value as? String) != address {
            field.tap()
            field.typeText(address)
        }
        app.buttons["connectHost"].tap()

        let pin = app.staticTexts["pairingPIN"]
        XCTAssertTrue(pin.waitForExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["pairingRoute"].exists)
        // The test runner (not the viewer) hands the ephemeral PIN to the lab.
        let code = pin.label.filter(\.isNumber)
        XCTAssertEqual(code.count, 4)
        try code.write(to: FileManager.default.temporaryDirectory.appendingPathComponent("streetlight-approve"),
                       atomically: true, encoding: .utf8)
        return address
    }

    @MainActor private func verifyControlPathRecovery(_ app: XCUIApplication) throws {
        func signal(_ name: String) throws {
            try Data().write(to: FileManager.default.temporaryDirectory.appendingPathComponent(name), options: .atomic)
        }
        try signal("streetlight-drop-ready")
        let reconnecting = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Reconnecting"),
                                                     object: app.staticTexts["sessionStatus"])
        let observed = XCTWaiter.wait(for: [reconnecting], timeout: 15)
        try signal("streetlight-drop-observed")
        XCTAssertEqual(observed, .completed)
        verifyVideo(app, detailsAlreadyShown: true)
        XCTAssertFalse(app.staticTexts["pairingPIN"].exists)
    }

    @MainActor private func verifyAudio(_ app: XCUIApplication) {
        let state = app.staticTexts["audioStatus"]
        let toggle = app.buttons["audioToggle"]
        XCTAssertEqual(state.label, "Audio muted")
        toggle.tap()
        let playing = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Audio playing"),
                                                object: state)
        XCTAssertEqual(XCTWaiter.wait(for: [playing], timeout: 10), .completed)
        let framesBeforeMute = Self.presentedCount(app.staticTexts["presentedFrames"].label)
        toggle.tap()
        XCTAssertEqual(state.label, "Audio muted")
        let continued = NSPredicate { _, _ in
            Self.presentedCount(app.staticTexts["presentedFrames"].label) > framesBeforeMute
        }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: continued, object: nil)], timeout: 8),
                       .completed)
    }

    @MainActor private func verifyVideo(_ app: XCUIApplication, detailsAlreadyShown: Bool = false) {
        let connected = XCTNSPredicateExpectation(predicate: NSPredicate(format: "label == %@", "Connected"),
                                                  object: app.staticTexts["sessionStatus"])
        XCTAssertEqual(XCTWaiter.wait(for: [connected], timeout: 15), .completed)
        XCTAssertEqual(app.staticTexts["sessionStatus"].label, "Connected")
        XCTAssertEqual(app.staticTexts["controlMode"].label, "View only")
        if !detailsAlreadyShown { app.buttons["streamDetails"].tap() }
        let presented = app.staticTexts["presentedFrames"]
        let frames = NSPredicate { _, _ in
            guard presented.exists else { return false }
            return Self.presentedCount(presented.label) > 10
        }
        XCTAssertEqual(XCTWaiter.wait(for: [XCTNSPredicateExpectation(predicate: frames, object: nil)], timeout: 12), .completed)
        XCTAssertEqual(app.staticTexts["decodeErrors"].label, "0 decoder errors")
        // A tap on the desktop must not forward input even when the host grants it.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.42)).tap()
    }

    @MainActor private func verifySustainedPlayback(_ app: XCUIApplication, seconds: Int, minimumFPS: Int = 20) async throws {
        let frames = app.staticTexts["presentedFrames"]
        func count() -> Int { Self.presentedCount(frames.label) }
        let initial = count()
        try await Task.sleep(for: .seconds(seconds))
        guard frames.exists else {
            XCTFail("The playback counter disappeared.")
            return
        }
        let delta = count() - initial
        XCTAssertGreaterThanOrEqual(delta, minimumFPS * seconds, "Expected at least \(minimumFPS) presented fps for this fixture")
        XCTAssertEqual(app.staticTexts["decodeErrors"].label, "0 decoder errors")
        print("Sustained playback: \(delta) presented frames in \(seconds) seconds")
    }

    private static func presentedCount(_ label: String) -> Int {
        // SwiftUI formats the count with locale-specific grouping separators.
        Int(label.compactMap(\.wholeNumberValue).map(String.init).joined()) ?? 0
    }
}
