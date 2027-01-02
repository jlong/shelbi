import SwiftUI

/// Times as the screens say them: "08:12", "2 hours ago".
enum When {
    static func clock(_ unix: Int64) -> String {
        Date(timeIntervalSince1970: TimeInterval(unix)).formatted(date: .omitted, time: .shortened)
    }

    static func ago(_ unix: Int64, now: Date = .now) -> String {
        let date = Date(timeIntervalSince1970: TimeInterval(unix))
        if now.timeIntervalSince(date) < 60 { return "just now" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return f.localizedString(for: date, relativeTo: now)
    }

    /// "It last answered at 08:12, 2 hours ago." or that it never has.
    static func lastAnswered(_ m: MachineView) -> String {
        guard let t = m.lastAnswered else { return "It hasn't answered this phone yet." }
        return "It last answered at \(clock(t)), \(ago(t))."
    }
}

extension MachineView {
    /// What kind of machine, for the header's icon.
    var systemImage: String { looksLikeMac ? "desktopcomputer" : "server.rack" }

    /// The line beside its name: "Mac · Tailscale", "Linux · Tailscale SSH".
    var reachLine: String { looksLikeMac ? "Mac · \(reach)" : reach }

    /// Whether what it shows is current.
    var isConnected: Bool { state == .connected }

    /// A state that needs the machine screen to explain it.
    var hasProblem: Bool {
        switch state {
        case .tooOld, .removed, .wrongHostKey, .denied, .unavailable: true
        default: false
        }
    }

    var projects: [ProjectView] { summary?.projects ?? [] }
}

/// The pill beside a machine's name.
struct StatusPill: View {
    var machine: MachineView

    var body: some View {
        switch machine.state {
        case .connected: Pill(text: "Connected", tone: .green)
        case .connecting, .waitingForApproval:
            HStack(spacing: 6) {
                ProgressView().controlSize(.mini).tint(Palette.primaryText)
                Text("Connecting")
            }
            .font(Typeface.geist(13, .medium))
            .foregroundStyle(Palette.primaryText)
            .padding(.horizontal, 10).padding(.vertical, 4)
            .background(Palette.primaryFill, in: Capsule())
        case .idle: Pill(text: "Not connected")
        case .asleep: Pill(text: "Asleep", systemImage: "moon", tone: .neutral)
        case .tooOld: Pill(text: "Update needed", tone: .yellow)
        case .removed: Pill(text: "Removed", tone: .red)
        case .wrongHostKey: Pill(text: "Host key changed", tone: .red)
        case .denied: Pill(text: "Turned away", tone: .red)
        case .unavailable: Pill(text: "Can't connect", tone: .red)
        }
    }
}

extension ConnectStep {
    /// Where it has got to, as the banner says it.
    var sentence: String {
        switch self {
        case .reaching(let address): "Reaching \(address)."
        case .signingIn: "Signing in with this phone's key."
        case .startingShelbi: "Starting Shelbi there."
        case .reading: "Reading what's new."
        }
    }
}

/// The banner over a screen while a machine connects: which machine, where it
/// has got to, and when what is showing is from.
struct ConnectingBanner: View {
    var machine: MachineView

    var body: some View {
        HStack(alignment: .top, spacing: 14) {
            ProgressView()
                .controlSize(.regular)
                .tint(Palette.primaryText)
                .padding(.top, 4)
            VStack(alignment: .leading, spacing: 2) {
                Text("Connecting to \(machine.name)…")
                    .font(Typeface.geist(16, .semibold))
                    .foregroundStyle(Palette.primaryText)
                Text(detail)
                    .font(Typeface.geist(15))
                    .foregroundStyle(Palette.primaryText.opacity(0.9))
                    .fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
        }
        .padding(16)
        .background(Palette.primaryFill, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .accessibilityElement(children: .combine)
    }

    private var detail: String {
        var text: String
        switch machine.state {
        case .connecting(let step):
            text = machine.tailscaleSsh && step == .signingIn ? "Signing in with your tailnet identity." : step.sentence
        case .waitingForApproval: text = "Waiting for you to approve it in the browser."
        default: text = ""
        }
        if let at = machine.summary?.at {
            text += " Showing what it sent at \(When.clock(at))."
        }
        return text
    }
}

/// A folder row for one project, as Projects draws it.
struct ProjectRow: View {
    var project: ProjectView
    var dimmed: Bool
    var lastAnswered: Int64?

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: "folder")
                .font(.system(size: 18))
                .foregroundStyle(Palette.icon)
                .frame(width: 44, height: 44)
                .background(Palette.fill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 8) {
                    Text(project.label)
                        .font(Typeface.geist(18, .medium))
                        .foregroundStyle(Palette.loud)
                        .lineLimit(2)
                    if project.zen != .off {
                        Pill(text: project.zen == .paused ? "Zen paused" : "Zen", tone: .green)
                    }
                }
                HStack(spacing: 7) {
                    if let dot = dotColor {
                        Circle().fill(dot).frame(width: 8, height: 8)
                    }
                    Text(subtitle)
                        .font(Typeface.geist(15))
                        .foregroundStyle(Palette.muted)
                        .lineLimit(1)
                }
            }
            Spacer(minLength: 8)
            Image(systemName: "chevron.right")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(Palette.icon)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .opacity(dimmed ? 0.6 : 1)
        .contentShape(Rectangle())
    }

    private var dotColor: Color? {
        if dimmed { return Palette.muted }
        return project.working > 0 || project.needsYou > 0 ? Palette.green : nil
    }

    private var subtitle: String {
        if dimmed, let t = lastAnswered { return "Last answered at \(When.clock(t))" }
        if project.unreadable { return "Couldn't be read on the machine" }
        var parts: [String] = []
        if project.needsYou > 0 { parts.append("\(project.needsYou) need\(project.needsYou == 1 ? "s" : "") you") }
        if project.working > 0 { parts.append("\(project.working) working") }
        if project.inReview > 0 && parts.count < 2 { parts.append("\(project.inReview) in review") }
        if project.runningJobs > 0 && parts.count < 2 {
            parts.append("\(project.runningJobs) job\(project.runningJobs == 1 ? "" : "s") running")
        }
        return parts.isEmpty ? "Idle" : parts.joined(separator: " · ")
    }
}

/// A divider inset past a row's icon.
struct RowDivider: View {
    var inset: CGFloat = 74
    var body: some View {
        Rectangle().fill(Palette.divider).frame(height: 1).padding(.leading, inset)
    }
}
