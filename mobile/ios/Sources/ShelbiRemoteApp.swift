import SwiftUI

@main
struct ShelbiRemoteApp: App {
    @State private var model = AppModel()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(model)
                // A pairing link opened from the system camera or another
                // app. Held until the app is unlocked.
                .onOpenURL { url in model.open(url) }
        }
        .onChange(of: scenePhase, initial: true) { _, phase in
            model.phaseChanged(phase)
        }
    }
}

/// The tabs. The lock and the privacy cover aren't drawn here but in a
/// window of their own above this one ([`CoverWindow`]), so they cover every
/// sheet, full-screen cover and dialog too.
struct RootView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        ZStack {
            TabView(selection: $model.tab) {
                Tab("Needs You", systemImage: "bell", value: AppModel.Tab.needsYou) {
                    NeedsYouView()
                }
                .badge(needsYouCount)
                Tab("Projects", systemImage: "square.stack", value: AppModel.Tab.projects) {
                    ProjectsView()
                }
                Tab("You", systemImage: "person", value: AppModel.Tab.you) {
                    YouView()
                }
            }
            .tint(Palette.accent)
            .font(Typeface.body)

            if model.locked && !model.coverReady {
                // The first moment, before the lock window is up.
                Palette.canvas.ignoresSafeArea()
            }
        }
        .background(WindowReader { model.attach(main: $0) })
    }

    private var needsYouCount: Int {
        model.machines.reduce(0) { $0 + Int($1.summary?.needsYou ?? 0) }
    }
}

/// A window above the app's own, in the same scene, for the lock and the
/// privacy cover. Sheets, full-screen covers and dialogs are presented in the
/// app's window, so a view in it can't cover them; this window can. While it
/// shows, it is the key window (a hardware keyboard types into it, and the
/// app's keyboard shortcuts don't fire), the app's window is hidden from
/// VoiceOver and takes no touches, and any text box there loses the focus.
@MainActor
final class CoverWindow {
    private let window: UIWindow
    private weak var main: UIWindow?

    init(scene: UIWindowScene, main: UIWindow, model: AppModel) {
        self.main = main
        window = UIWindow(windowScene: scene)
        window.windowLevel = .alert + 1
        let host = UIHostingController(rootView: CoverLayer().environment(model))
        host.view.backgroundColor = .clear
        window.rootViewController = host
        window.accessibilityViewIsModal = true
        window.isHidden = true
    }

    func show(_ on: Bool) {
        if on {
            guard window.isHidden else { return }
            main?.endEditing(true)
            main?.accessibilityElementsHidden = true
            main?.isUserInteractionEnabled = false
            window.makeKeyAndVisible()
            UIAccessibility.post(notification: .screenChanged, argument: window)
        } else {
            guard !window.isHidden else { return }
            window.isHidden = true
            main?.accessibilityElementsHidden = false
            main?.isUserInteractionEnabled = true
            main?.makeKey()
            UIAccessibility.post(notification: .screenChanged, argument: nil)
        }
    }
}

/// What the lock window draws: the lock, or the privacy cover.
struct CoverLayer: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        ZStack {
            if model.locked {
                LockView()
            } else {
                // What the app switcher shows: nothing from a machine.
                PrivacyCover()
            }
        }
        .animation(.easeOut(duration: 0.2), value: model.locked)
    }
}

/// Hands over the window a view lands in.
struct WindowReader: UIViewRepresentable {
    var found: (UIWindow) -> Void

    func makeUIView(context: Context) -> ReaderView { ReaderView(found: found) }
    func updateUIView(_ view: ReaderView, context: Context) {}

    final class ReaderView: UIView {
        let found: (UIWindow) -> Void
        init(found: @escaping (UIWindow) -> Void) {
            self.found = found
            super.init(frame: .zero)
            isUserInteractionEnabled = false
            isAccessibilityElement = false
        }
        required init?(coder: NSCoder) { nil }
        override func didMoveToWindow() {
            super.didMoveToWindow()
            if let window { found(window) }
        }
    }
}

/// The app's icon, when it is in the app switcher. Opaque: a blur alone lets
/// the shape of a sheet (a pairing link's box, say) show through.
struct PrivacyCover: View {
    var body: some View {
        ZStack {
            Palette.canvas.ignoresSafeArea()
            Rectangle().fill(.ultraThinMaterial).ignoresSafeArea()
            AppIconImage(size: 96)
        }
    }
}

struct AppIconImage: View {
    var size: CGFloat
    var body: some View {
        Image(uiImage: UIImage(named: "command-grille-512") ?? UIImage())
            .resizable()
            .interpolation(.high)
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

/// App lock: why it locks, and how to unlock.
struct LockView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        ZStack {
            Palette.canvas.ignoresSafeArea()
            Rectangle().fill(.ultraThinMaterial).ignoresSafeArea()
            VStack(spacing: 0) {
                Spacer()
                AppIconImage(size: 92)
                    .padding(2)
                    .background(Palette.cell.opacity(0.55), in: RoundedRectangle(cornerRadius: 26, style: .continuous))
                    .padding(.bottom, 28)
                Text("Shelbi Remote is locked")
                    .font(Typeface.heading)
                    .foregroundStyle(Palette.loud)
                    .padding(.bottom, 10)
                Text("It locks when you leave it, because a paired phone can type into your shells.")
                    .font(Typeface.geist(16))
                    .foregroundStyle(Palette.muted)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 40)
                    .padding(.bottom, 40)
                Image(systemName: biometryIcon)
                    .font(.system(size: 46, weight: .light))
                    .foregroundStyle(Palette.cyan)
                    .padding(.bottom, 24)
                    .accessibilityHidden(true)
                Button("Unlock with \(model.biometryName)") { model.unlock() }
                    .buttonStyle(.primary)
                    .padding(.horizontal, 56)
                Button("Enter Passcode") { model.unlock() }
                    .buttonStyle(LinkButtonStyle())
                    .padding(.top, 14)
                #if DEBUG
                // Debug builds only, for the UI tests: what is waiting behind
                // the lock, which they can't see (nothing behind it can be).
                Text(model.behindLock)
                    .font(.system(size: 1))
                    .foregroundStyle(.clear)
                    .accessibilityIdentifier("debug.behind-lock")
                #endif
                if let problem = model.lockProblem {
                    Text(problem)
                        .font(Typeface.sub)
                        .foregroundStyle(Palette.dangerText)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 40)
                        .padding(.top, 18)
                }
                Spacer()
                Spacer()
            }
        }
    }

    private var biometryIcon: String {
        switch model.biometryName {
        case "Touch ID": "touchid"
        case "Optic ID": "opticid"
        case "Face ID": "faceid"
        default: "lock"
        }
    }
}
