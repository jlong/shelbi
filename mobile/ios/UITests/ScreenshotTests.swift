import XCTest

/// Walks the app's screens and saves a picture of each, for the hand-off.
///
/// Run one test at a time with `-only-testing`, setting the machine up in
/// between (see mobile/README.md). Settings come from the environment with
/// xcodebuild's `TEST_RUNNER_` prefix: `SHOT_DIR` (where pictures go),
/// `SHOT_SUFFIX` (`dark` or `light`), `PAIR_URL`, `MACHINE`, `WAIT_FOR`, `NAME`.
@MainActor
final class ScreenshotTests: XCTestCase {
    private let env = ProcessInfo.processInfo.environment
    private var app: XCUIApplication!

    override func setUp() async throws {
        continueAfterFailure = false
        app = XCUIApplication()
        app.launchArguments = ["-ShelbiNoLock"]
    }

    private func shot(_ name: String) {
        let dir = env["SHOT_DIR"] ?? NSTemporaryDirectory()
        let suffix = env["SHOT_SUFFIX"] ?? "dark"
        let url = URL(fileURLWithPath: dir).appendingPathComponent("\(name)-\(suffix).png")
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: url)
    }

    private func settle(_ seconds: Double = 0.8) {
        RunLoop.current.run(until: Date().addingTimeInterval(seconds))
    }

    /// The lock screen: launched without skipping it.
    func testLock() {
        app.launchArguments = []
        app.launch()
        settle(2)
        shot("lock")
    }

    /// No machines yet, Add Machine, Enter Details and On Tailscale SSH.
    func testAddMachine() {
        app.launch()
        settle()
        shot("projects-empty")
        app.buttons["Add Machine"].firstMatch.tap()
        settle(1.5)
        shot("addmachine")
        app.buttons["Enter Details Instead"].tap()
        settle(1.2)
        shot("enterdetails")
        let box = app.textFields.firstMatch
        box.tap()
        box.typeText("shelbi-remote://pair?v=1&m=studio&u=you&p=22&a=studio.local&h=ssh-ed25519:q3Xh&k=AAAA&x=1700000000&t=0")
        app.buttons["Continue"].tap()
        settle()
        app.swipeDown() // keyboard
        settle()
        shot("enterdetails-expired")
        app.buttons["Cancel"].tap()
        settle(1)
        app.buttons["On Tailscale SSH"].tap()
        settle(1.2)
        shot("tailnet")
    }

    /// On Tailscale SSH, by address: the host key check (Cancel the default).
    func testTailnetFallback() {
        app.launch()
        settle()
        app.buttons["Add Machine"].firstMatch.tap()
        settle(1)
        app.buttons["On Tailscale SSH"].tap()
        settle(1)
        let fields = app.textFields
        fields.element(boundBy: 0).tap()
        fields.element(boundBy: 0).typeText(env["ADDRESS"] ?? "127.0.0.1")
        fields.element(boundBy: 1).tap()
        fields.element(boundBy: 1).typeText(env["USER_NAME"] ?? "you")
        fields.element(boundBy: 2).tap()
        fields.element(boundBy: 2).press(forDuration: 0.6)
        fields.element(boundBy: 2).typeText(XCUIKeyboardKey.delete.rawValue + XCUIKeyboardKey.delete.rawValue + (env["PORT"] ?? "22"))
        app.buttons["Continue"].tap()
        XCTAssertTrue(app.buttons["The Keys Match, Add It"].waitForExistence(timeout: 20))
        settle()
        shot("tailnet-hostkey")
        if env["ADD"] == "1" {
            app.buttons["The Keys Match, Add It"].tap()
            settle(2)
        }
    }

    /// Open a pairing link, confirm, and see the machine connect.
    func testPair() throws {
        let url = try XCTUnwrap(env["PAIR_URL"].flatMap(URL.init(string:)))
        app.launch()
        settle()
        app.open(url)
        let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        if springboard.buttons["Open"].waitForExistence(timeout: 4) {
            springboard.buttons["Open"].tap()
        }
        XCTAssertTrue(app.buttons["Add Machine"].waitForExistence(timeout: 10))
        settle(1.2)
        shot(env["CONFIRM_NAME"] ?? "confirm")
        app.buttons["Add Machine"].firstMatch.tap()
        if env["PAIR_ONLY"] == "1" {
            settle(4)
            return
        }
        XCTAssertTrue(app.staticTexts["Connected"].waitForExistence(timeout: 30))
        settle(1.5)
        shot("projects-connected")
        openMachine()
        shot("machine-connected")
    }

    /// Launch and wait for a state (`WAIT_FOR`, the pill's words), then take
    /// Projects and the machine's own screen as `NAME`.
    func testState() throws {
        let name = try XCTUnwrap(env["NAME"])
        let wait = try XCTUnwrap(env["WAIT_FOR"])
        if env["APPROVAL"] == "1" { app.launchArguments.append("-ShelbiShowApproval") }
        app.launch()
        if env["EARLY"] == "1" {
            settle(1.5)
            shot("projects-\(name)")
            openMachine()
            shot("machine-\(name)")
            return
        }
        XCTAssertTrue(app.staticTexts[wait].waitForExistence(timeout: 40), "never \(wait)")
        settle(1.5)
        shot("projects-\(name)")
        openMachine()
        shot("machine-\(name)")
    }

    /// The You tab.
    func testYou() {
        app.launch()
        settle()
        app.tabBars.buttons["You"].tap()
        settle(1)
        shot("you")
    }

    private func openMachine() {
        let machine = (env["MACHINE"] ?? "").uppercased()
        app.staticTexts[machine].firstMatch.tap()
        settle(1.5)
    }
}
