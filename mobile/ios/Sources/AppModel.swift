import Foundation
import LocalAuthentication
import Observation
import SwiftUI
import UIKit

/// The app's state: the core, the machines it draws, and the lock.
///
/// Everything the app knows about machines comes from the core; this only
/// mirrors `Core.machines()` on the main actor whenever the core says
/// something changed, and forwards the app's comings and goings.
@MainActor
@Observable
final class AppModel {
    private(set) var machines: [MachineView] = []
    private(set) var startError: String?
    /// The app is locked behind Face ID, Touch ID or the passcode.
    private(set) var locked: Bool
    /// The app lock is on (the default).
    private(set) var lockEnabled: Bool
    /// Set when the device has no passcode, so the lock can't work and the
    /// You tab says why. Checked again each time the app comes back.
    private(set) var lockUnavailable: String?
    /// Why the lock couldn't check it's you just now. It stays locked.
    private(set) var lockProblem: String?
    /// Bumped each time the app locks: anything holding a pasted pairing
    /// link drops it.
    private(set) var lockCount = 0
    /// The lock window is up, so the app's own window may draw.
    private(set) var coverReady = false
    /// A pairing link opened from outside (the system camera), waiting for
    /// the confirm sheet. Only ever set while unlocked.
    var openedCode: String?
    /// Which tab is showing.
    var tab: Tab = .projects

    enum Tab: Hashable { case needsYou, projects, you }

    @ObservationIgnored private var core: Core?
    @ObservationIgnored private var authenticating = false
    /// A link opened while locked, held until the app is unlocked.
    private var heldCode: String?
    /// The app is coming back from the background (or starting), so
    /// becoming active asks to unlock by itself. Not after the unlock
    /// prompt's own coming and going, which would ask again and again.
    @ObservationIgnored private var returning = true
    @ObservationIgnored private var phase: ScenePhase = .inactive
    @ObservationIgnored private var cover: CoverWindow?

    init() {
        let dir = Self.dataDirectory()
        let bridge = ListenerBridge()
        var lock = true
        do {
            let core = try Core(
                dataDir: dir.path,
                phoneName: UIDevice.current.name,
                client: "Shelbi Remote \(Self.appVersion) (iOS)",
                appVersion: Self.appVersion,
                keys: EnclaveKeys(),
                listener: bridge)
            self.core = core
            lock = core.appLock()
        } catch {
            startError = (error as? CoreError)?.text ?? error.localizedDescription
        }
        lockEnabled = lock
        locked = lock
        machines = core?.machines() ?? []
        #if DEBUG
        // Debug builds only, for screenshots in a Simulator with no passcode.
        if ProcessInfo.processInfo.arguments.contains("-ShelbiNoLock") {
            locked = false
        }
        #endif
        bridge.model = self
    }

    static var appVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0.1.0"
    }

    /// Application Support/Machines: complete file protection (unreadable while
    /// the phone is locked), and left out of backups, since the keys its
    /// records name never leave this phone's Secure Enclave.
    static func dataDirectory() -> URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        var dir = base.appendingPathComponent("Machines", isDirectory: true)
        try? FileManager.default.createDirectory(
            at: dir, withIntermediateDirectories: true,
            attributes: [.protectionKey: FileProtectionType.complete])
        try? FileManager.default.setAttributes([.protectionKey: FileProtectionType.complete], ofItemAtPath: dir.path)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? dir.setResourceValues(values)
        return dir
    }

    func refresh() {
        machines = core?.machines() ?? []
        #if DEBUG
        // Debug builds only, for the hand-off screenshots: a test SSH server
        // can't hold a sign-in open behind its banner the way Tailscale SSH
        // does, so this draws a Tailscale SSH machine as waiting for approval,
        // with the banner the core's stand-in test sends.
        if ProcessInfo.processInfo.arguments.contains("-ShelbiShowApproval") {
            for i in machines.indices where machines[i].tailscaleSsh {
                machines[i].state = .waitingForApproval(
                    message: "# Tailscale SSH requires an additional check.\n# To authenticate, visit: https://login.tailscale.com/a/l1b2c3d4e5",
                    url: "https://login.tailscale.com/a/l1b2c3d4e5")
            }
        }
        #endif
    }

    func machine(_ id: String) -> MachineView? {
        machines.first { $0.id == id }
    }

    var keysHardwareBacked: Bool { core?.keysHardwareBacked() ?? false }

    // MARK: - Coming and going

    func phaseChanged(_ new: ScenePhase) {
        phase = new
        switch new {
        case .active: becameActive()
        case .background: enteredBackground()
        default: break
        }
        updateCover()
    }

    /// The app is in front: read again what the core couldn't while the
    /// phone was locked, unlock if needed, then connect. Nothing connects
    /// while it is locked.
    private func becameActive() {
        if let core, core.reload() {
            // Settings that couldn't be read meant the lock was on. Now they
            // say what the user chose.
            let on = core.appLock()
            lockEnabled = on
            if !on && locked { setLocked(false) }
            refresh()
        }
        if locked {
            if returning {
                returning = false
                unlock()
            }
        } else {
            returning = false
            core?.connectAll()
        }
    }

    /// The app left the front: close every connection, and lock. Whether the
    /// lock can work is checked again when it comes back.
    private func enteredBackground() {
        core?.disconnectAll()
        returning = true
        if lockEnabled {
            setLocked(true)
        }
    }

    /// A link opened from outside: held while locked, shown once unlocked.
    func open(_ url: URL) {
        if locked {
            heldCode = url.absoluteString
        } else {
            openedCode = url.absoluteString
            tab = .projects
        }
    }

    // MARK: - App lock

    private func setLocked(_ on: Bool) {
        guard on != locked else { return }
        locked = on
        if on {
            lockCount += 1
            lockProblem = nil
        } else if let held = heldCode {
            heldCode = nil
            openedCode = held
            tab = .projects
        }
        updateCover()
    }

    func unlock() {
        guard locked, !authenticating else { return }
        let context = LAContext()
        var error: NSError?
        var canCheck = context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &error)
        #if DEBUG
        if let debug = Self.debugLockError() {
            canCheck = false
            error = debug
        }
        #endif
        guard canCheck else {
            if error?.domain == LAErrorDomain && error?.code == LAError.Code.passcodeNotSet.rawValue {
                // No passcode on this phone: there is nothing to unlock with,
                // and the You tab says so.
                lockUnavailable = "Set a passcode on this iPhone to lock Shelbi Remote."
                lockProblem = nil
                setLocked(false)
                core?.connectAll()
            } else {
                // Anything else: stay locked, and say why.
                lockProblem = "This iPhone can't check it's you right now\(error.map { ": \($0.localizedDescription)" } ?? ".")"
            }
            return
        }
        lockUnavailable = nil
        lockProblem = nil
        authenticating = true
        context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "Unlock Shelbi Remote") { ok, _ in
            Task { @MainActor in
                self.authenticating = false
                if ok {
                    self.setLocked(false)
                    self.core?.connectAll()
                }
            }
        }
    }

    #if DEBUG
    /// Debug builds only, for the UI tests: whether a link is open behind the
    /// lock, or held for after it.
    var behindLock: String {
        openedCode != nil ? "link open" : heldCode != nil ? "link held" : "nothing"
    }
    #endif

    #if DEBUG
    /// Debug builds only, for the UI tests: why the lock can't check, where a
    /// Simulator can't say it. A Simulator always has a passcode, so with
    /// `-ShelbiNoPasscodeUnlessEnrolled` Face ID not being enrolled stands in
    /// for no passcode (the test enrolls it to "set one");
    /// `-ShelbiLockCantCheck` is any other reason.
    private static func debugLockError() -> NSError? {
        let args = ProcessInfo.processInfo.arguments
        if args.contains("-ShelbiLockCantCheck") {
            return NSError(domain: LAErrorDomain, code: LAError.Code.notInteractive.rawValue,
                           userInfo: [NSLocalizedDescriptionKey: "Authentication isn't available."])
        }
        if args.contains("-ShelbiNoPasscodeUnlessEnrolled"),
           !LAContext().canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil) {
            return NSError(domain: LAErrorDomain, code: LAError.Code.passcodeNotSet.rawValue)
        }
        return nil
    }
    #endif

    // MARK: - The lock window

    /// The app's window is up: put the lock window over it, in the same
    /// scene, above every sheet and dialog the app shows.
    func attach(main window: UIWindow) {
        guard cover == nil, let scene = window.windowScene else { return }
        cover = CoverWindow(scene: scene, main: window, model: self)
        coverReady = true
        updateCover()
    }

    /// Locked, or out of the front with the lock on (what the app switcher
    /// shows).
    var covered: Bool {
        locked || (phase != .active && lockEnabled)
    }

    private func updateCover() {
        cover?.show(covered)
    }

    var biometryName: String {
        let context = LAContext()
        _ = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil)
        switch context.biometryType {
        case .faceID: return "Face ID"
        case .touchID: return "Touch ID"
        case .opticID: return "Optic ID"
        default: return "Passcode"
        }
    }

    func setLockEnabled(_ on: Bool) {
        do {
            try core?.setAppLock(on: on)
            lockEnabled = on
            updateCover()
        } catch {
            startError = (error as? CoreError)?.text
        }
    }

    // MARK: - Machines

    func connect(_ id: String) { core?.connect(id: id) }
    func cancel(_ id: String) { core?.cancel(id: id) }

    func remove(_ id: String) {
        try? core?.remove(id: id)
        refresh()
    }

    func readCode(_ text: String) throws -> PairingOffer {
        guard let core else { throw CoreError.Storage(message: startError ?? "The app didn't start.") }
        return try core.readCode(text: text)
    }

    /// Pair (or keep, on Tailscale SSH) the machine `offer` names. Waits on
    /// the network, off the main actor.
    func add(_ offer: PairingOffer) async throws -> String {
        guard let core else { throw CoreError.Storage(message: startError ?? "The app didn't start.") }
        return try await Task.detached { try core.add(offer: offer) }.value
    }

    func tailnetOffer(address: String, user: String, port: UInt16) async throws -> PairingOffer {
        guard let core else { throw CoreError.Storage(message: startError ?? "The app didn't start.") }
        return try await Task.detached { try core.tailnetOffer(address: address, user: user, port: port) }.value
    }

    func cancelAdd() { core?.cancelAdd() }
}

/// The core's listener: it may call from any thread, so it hops to the main
/// actor and has the model read the machines again.
final class ListenerBridge: CoreListener, @unchecked Sendable {
    weak var model: AppModel?

    func machinesChanged() {
        Task { @MainActor [weak self] in self?.model?.refresh() }
    }
}

extension CoreError {
    var text: String {
        switch self {
        case .BadCode(let m), .Expired(let m), .Pairing(let m), .Connection(let m), .Key(let m), .Storage(let m):
            return m
        case .NoSuchMachine:
            return "There's no machine by that name on this phone."
        }
    }
}

func errorText(_ error: Error) -> String {
    (error as? CoreError)?.text ?? error.localizedDescription
}
