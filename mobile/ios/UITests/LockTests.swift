import notify
import XCTest

/// The app lock, started locked (no `-ShelbiNoLock`): it covers sheets, holds
/// a link opened while locked, and is what the app switcher shows.
///
/// The Simulator's Face ID is enrolled at the start, so the lock holds until
/// the test answers the Face ID prompt with a match, as the Simulator's
/// Features ▸ Face ID menu does. Pictures go to `SHOT_DIR` with `SHOT_SUFFIX`,
/// as in `ScreenshotTests`.
@MainActor
final class LockTests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private var app: XCUIApplication!

    /// An expired code: enough to open Add Machine, never enough to pair.
    private let link = URL(string: "shelbi-remote://pair?v=1&m=studio&u=you&p=22&a=studio.local&h=ssh-ed25519:q3Xh&k=AAAA&x=1700000000&t=0")!

    override func setUp() async throws {
        continueAfterFailure = false
        Self.faceID("com.apple.BiometricKit.enrollmentChanged", state: 1)
        app = XCUIApplication()
        app.launchArguments = []
    }

    private static func faceID(_ name: String, state: UInt64? = nil) {
        if let state {
            var token: Int32 = 0
            notify_register_check(name, &token)
            notify_set_state(token, state)
        }
        notify_post(name)
    }

    private var lockShows: Bool { app.staticTexts["Shelbi Remote is locked"].exists }
    private var behind: String { app.staticTexts["debug.behind-lock"].label }

    private func shot(_ name: String) {
        let dir = env["SHOT_DIR"] ?? NSTemporaryDirectory()
        let suffix = env["SHOT_SUFFIX"] ?? "dark"
        let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name)-\(suffix).png")
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
    }

    private func settle(_ seconds: Double = 0.8) {
        RunLoop.current.run(until: Date().addingTimeInterval(seconds))
    }

    private func waitForLock(_ shown: Bool, timeout: Double = 8) -> Bool {
        let until = Date().addingTimeInterval(timeout)
        while Date() < until {
            if lockShows == shown { return true }
            settle(0.2)
        }
        return lockShows == shown
    }

    /// Answer the Face ID prompt with a match, asking for it first if the app
    /// isn't already.
    private func unlock() {
        for _ in 0..<3 {
            settle(1)
            Self.faceID("com.apple.BiometricKit_Sim.pearl.match")
            if waitForLock(false, timeout: 3) { return }
            let button = app.buttons["Unlock with Face ID"]
            if button.exists { button.tap() }
        }
        XCTAssertTrue(waitForLock(false), "never unlocked")
    }

    private func openLink() {
        app.open(link)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        if springboard.buttons["Open"].waitForExistence(timeout: 4) {
            springboard.buttons["Open"].tap()
        }
        settle(1.5)
    }

    /// A link opened while locked doesn't show Add Machine until unlocked.
    func testLinkOpenedWhileLockedWaitsForUnlock() {
        app.launch()
        XCTAssertTrue(waitForLock(true), "starts locked")
        openLink()
        XCTAssertTrue(lockShows, "still locked")
        XCTAssertEqual(behind, "link held", "nothing opens behind the lock")
        XCTAssertFalse(app.navigationBars["Add Machine"].exists)
        shot("lock-link-held")

        unlock()
        XCTAssertTrue(app.navigationBars["Add Machine"].waitForExistence(timeout: 5), "opens once unlocked")
        settle(1.5)
        shot("lock-link-after-unlock")
    }

    /// Leaving with a sheet open comes back to the lock; the app switcher
    /// shows the cover, not the sheet; a pasted link is gone afterwards.
    func testLeavingWithASheetOpenComesBackToTheLock() {
        app.launch()
        XCTAssertTrue(waitForLock(true), "starts locked")
        unlock()

        app.buttons["Add Machine"].firstMatch.tap()
        XCTAssertTrue(app.buttons["Enter Details Instead"].waitForExistence(timeout: 5))
        app.buttons["Enter Details Instead"].tap()
        let box = app.textFields.firstMatch
        XCTAssertTrue(box.waitForExistence(timeout: 5))
        box.tap()
        box.typeText(link.absoluteString)
        settle()
        XCTAssertEqual(box.value as? String, link.absoluteString)

        // The app switcher: swipe up from the bottom edge and hold.
        let bottom = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.998))
        let middle = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.55))
        bottom.press(forDuration: 0.05, thenDragTo: middle, withVelocity: .slow, thenHoldForDuration: 1.2)
        settle(1.5)
        shot("lock-app-switcher")

        // Home from the switcher can land back in the app: press it until
        // the app is really in the background.
        for _ in 0..<3 where app.state == .runningForeground {
            XCUIDevice.shared.press(.home)
            settle(1.5)
        }
        XCTAssertNotEqual(app.state, .runningForeground, "left the app")
        app.activate()
        XCTAssertTrue(waitForLock(true), "comes back to the lock")
        XCTAssertEqual(app.textFields.count, 0, "nothing behind the lock can be reached")
        XCTAssertFalse(app.buttons["Continue"].exists)
        settle(0.5)
        shot("lock-over-sheet")

        unlock()
        XCTAssertTrue(app.navigationBars["Enter Details"].waitForExistence(timeout: 5), "the sheet is still there")
        let again = app.textFields.firstMatch
        XCTAssertTrue(again.waitForExistence(timeout: 5))
        XCTAssertNotEqual(again.value as? String, link.absoluteString, "the pasted link was dropped")
        settle()
        shot("lock-sheet-after-unlock")
    }

    /// No passcode: the lock can't work, so the app opens and the You tab
    /// says why. Once there is one, the app locks again the next time it
    /// comes back, without a restart.
    func testNoPasscodeOpensThenAPasscodeLocksAgain() {
        // A Simulator always has a passcode: with this, Face ID not enrolled
        // stands in for none, and enrolling it for setting one.
        app.launchArguments = ["-ShelbiNoPasscodeUnlessEnrolled"]
        Self.faceID("com.apple.BiometricKit.enrollmentChanged", state: 0)
        app.launch()
        XCTAssertTrue(waitForLock(false), "nothing to unlock with")
        app.tabBars.buttons["You"].tap()
        XCTAssertTrue(app.staticTexts["Set a passcode on this iPhone to lock Shelbi Remote."].waitForExistence(timeout: 5))
        settle()
        shot("lock-no-passcode")

        Self.faceID("com.apple.BiometricKit.enrollmentChanged", state: 1)
        XCUIDevice.shared.press(.home)
        settle(1.5)
        app.activate()
        XCTAssertTrue(waitForLock(true), "locks again once it can")
        unlock()
        XCTAssertFalse(app.staticTexts["Set a passcode on this iPhone to lock Shelbi Remote."].exists)
    }

    /// Unable to check for any other reason: it stays locked and says why.
    func testCantCheckStaysLocked() {
        app.launchArguments = ["-ShelbiLockCantCheck"]
        app.launch()
        XCTAssertTrue(waitForLock(true))
        let why = app.staticTexts.containing(NSPredicate(format: "label BEGINSWITH %@", "This iPhone can't check it's you")).firstMatch
        XCTAssertTrue(why.waitForExistence(timeout: 5), "says why")
        app.buttons["Unlock with Face ID"].tap()
        settle(1.5)
        XCTAssertTrue(lockShows, "still locked")
        shot("lock-cant-check")
    }
}
