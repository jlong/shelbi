import SwiftUI

/// One machine: its connection, said plainly, and its summary.
struct MachineScreen: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    var id: String
    @State private var showLastSummary = false
    @State private var confirmRemove = false
    @State private var pairAgain = false

    var body: some View {
        SwiftUI.Group {
            if let machine = model.machine(id) {
                content(machine)
                    .navigationTitle(machine.name)
                    .toolbar { menu(machine) }
                    .confirmationDialog(
                        "Remove \(machine.name) from this phone?", isPresented: $confirmRemove, titleVisibility: .visible
                    ) {
                        Button("Remove \(machine.name)", role: .destructive) {
                            model.remove(machine.id)
                            dismiss()
                        }
                    } message: {
                        Text("This phone forgets \(machine.name) and deletes its key for it. To take the phone off \(machine.name) too, remove it there in Settings ▸ Phones.")
                    }
            } else {
                Color.clear.onAppear { dismiss() }
            }
        }
        .navigationBarTitleDisplayMode(.inline)
        .background(Palette.screen)
        .tint(Palette.loud)
        .fullScreenCover(isPresented: $pairAgain) { AddMachineView(initialCode: nil) }
    }

    @ToolbarContentBuilder
    private func menu(_ machine: MachineView) -> some ToolbarContent {
        ToolbarItem(placement: .topBarTrailing) {
            Menu {
                if machine.state.isBusy {
                    Button("Stop Connecting", systemImage: "xmark") { model.cancel(machine.id) }
                } else {
                    Button("Connect Again", systemImage: "arrow.clockwise") { model.connect(machine.id) }
                }
                Button("Remove From This Phone", systemImage: "trash", role: .destructive) { confirmRemove = true }
            } label: {
                Image(systemName: "ellipsis")
            }
            .accessibilityLabel("More")
        }
    }

    @ViewBuilder
    private func content(_ m: MachineView) -> some View {
        switch m.state {
        case .connected:
            SummaryList(machine: m, dimmed: false)
        case .idle, .connecting:
            SummaryList(machine: m, dimmed: true, banner: m.state.isBusy)
        case .waitingForApproval(let message, let url):
            StateScreen(
                icon: "checkmark.shield", tint: Palette.cyan,
                title: "Approve this phone in your browser",
                text: "Tailscale SSH asks for a check before \(m.name) lets this phone in. Open the link, approve it, and the app carries on by itself."
            ) {
                if !message.isEmpty {
                    Text(message)
                        .font(Typeface.mono(13))
                        .foregroundStyle(Palette.codeText)
                        .padding(12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Palette.codeBackground, in: RoundedRectangle(cornerRadius: 12))
                }
                if let url, let link = URL(string: url) {
                    Button { openURL(link) } label: { Label("Open the Approval Link", systemImage: "safari") }
                        .buttonStyle(.primary)
                }
                Button("Cancel") { model.cancel(m.id) }.buttonStyle(LinkButtonStyle())
            }
        case .asleep(let detail):
            if showLastSummary {
                SummaryList(machine: m, dimmed: true)
            } else {
                StateScreen(
                    icon: "moon", tint: Palette.icon,
                    title: "\(m.name) is asleep",
                    text: asleepText(m, detail: detail)
                ) {
                    tryAgain(m)
                    if m.summary != nil {
                        Button("Show Last Summary") { showLastSummary = true }.buttonStyle(LinkButtonStyle())
                    }
                }
            }
        case .tooOld(let needs, let runs, _):
            StateScreen(
                icon: "arrow.down.to.line", tint: Palette.yellow,
                title: "Shelbi on \(m.name) needs \(needs) or later",
                text: "\(m.name) runs \(runs.map { "Shelbi \($0)" } ?? "an older Shelbi"), which can't talk to Shelbi Remote. Update it on \(m.name), then try again."
            ) {
                ForEach(updateCommands(), id: \.command) { command in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(command.label).font(Typeface.sub).foregroundStyle(Palette.muted)
                        CommandBox(command: command.command)
                    }
                }
                tryAgain(m)
            }
        case .removed(let detail):
            StateScreen(
                icon: "key", tint: Palette.red,
                title: "This phone was removed from \(m.name)",
                text: "\(detail) Nothing from \(m.name) is kept on this phone."
            ) {
                Button { pairAgain = true } label: { Label("Pair Again", systemImage: "qrcode") }
                    .buttonStyle(.primary)
                Button("Remove \(m.name) From This Phone") { confirmRemove = true }
                    .buttonStyle(.danger)
            }
        case .wrongHostKey(let presented, let expected, let address):
            StateScreen(
                icon: "exclamationmark.shield", tint: Palette.red,
                title: "\(m.name)'s host key changed",
                text: "It presented another key than the one it paired with, so this phone stopped before signing in. That happens when a machine is set up again or its SSH keys are replaced, and also when something else answers in its place."
            ) {
                RowGroup {
                    KeyRow(label: "Paired with", key: expected)
                    RowDivider(inset: 16)
                    KeyRow(label: "Presented at \(address)", key: presented)
                }
                Text("If you replaced \(m.name)'s keys, remove it from this phone and pair it again with a new code.")
                    .font(Typeface.sub).foregroundStyle(Palette.muted).multilineTextAlignment(.center)
                Button("Remove \(m.name) From This Phone") { confirmRemove = true }
                    .buttonStyle(.danger)
                tryAgain(m, style: .plain)
            }
        case .denied(let message):
            StateScreen(
                icon: "hand.raised", tint: Palette.red,
                title: "Tailscale SSH turned this phone away",
                text: "\(m.name)'s tailnet rules didn't let you sign in from this phone. Tailscale said:"
            ) {
                Text(message)
                    .font(Typeface.mono(13))
                    .foregroundStyle(Palette.codeText)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Palette.codeBackground, in: RoundedRectangle(cornerRadius: 12))
                tryAgain(m)
            }
        case .unavailable(let title, let message):
            StateScreen(icon: "exclamationmark.triangle", tint: Palette.red, title: title, text: message) {
                tryAgain(m)
            }
        }
    }

    private func asleepText(_ m: MachineView, detail: String) -> String {
        var text = When.lastAnswered(m)
        if m.looksLikeMac {
            text += " A Mac has to be awake, with Remote Login on, for this phone to reach it."
        } else {
            text += " \(detail)"
        }
        return text + " Its sessions pick up where they were when it wakes."
    }

    private func tryAgain(_ m: MachineView, style: TintedButtonStyle.Kind = .primary) -> some View {
        Button { model.connect(m.id) } label: { Label("Try Again", systemImage: "arrow.clockwise") }
            .buttonStyle(TintedButtonStyle(kind: style))
    }
}

/// A full-screen state: an icon, what happened, and what to do.
struct StateScreen<Actions: View>: View {
    var icon: String
    var tint: Color
    var title: String
    var text: String
    @ViewBuilder var actions: Actions

    var body: some View {
        GeometryReader { geo in
        ScrollView {
            VStack(spacing: 0) {
                Image(systemName: icon)
                    .font(.system(size: 30, weight: .regular))
                    .foregroundStyle(tint)
                    .frame(width: 64, height: 64)
                    .background(tint.opacity(0.16), in: Circle())
                    .padding(.bottom, 20)
                    .accessibilityHidden(true)
                Text(title)
                    .font(Typeface.heading)
                    .foregroundStyle(Palette.loud)
                    .multilineTextAlignment(.center)
                    .padding(.bottom, 10)
                Text(text)
                    .font(Typeface.geist(16))
                    .foregroundStyle(Palette.muted)
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.bottom, 26)
                VStack(spacing: 14) { actions }
                    .padding(.horizontal, 24)
            }
            .padding(.horizontal, 24)
            .padding(.vertical, 32)
            .frame(maxWidth: .infinity, minHeight: geo.size.height * 0.9)
        }
        .scrollBounceBehavior(.basedOnSize)
        }
    }
}

struct KeyRow: View {
    var label: String
    var key: String
    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(Typeface.sub).foregroundStyle(Palette.muted)
            Text(key.isEmpty ? "None" : key)
                .font(Typeface.mono(13))
                .foregroundStyle(Palette.loud)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
    }
}

/// A machine's summary: its projects and counts, dimmed when it is what the
/// machine last sent rather than current.
struct SummaryList: View {
    var machine: MachineView
    var dimmed: Bool
    var banner = false

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                if banner { ConnectingBanner(machine: machine) }
                if let summary = machine.summary {
                    RowGroup {
                        CountRow(label: "Need you", value: summary.needsYou)
                        RowDivider(inset: 16)
                        CountRow(label: "Agents working", value: summary.working)
                        RowDivider(inset: 16)
                        CountRow(label: "Projects", value: UInt32(summary.projects.count))
                    }
                    .opacity(dimmed ? 0.6 : 1)
                    if !summary.projects.isEmpty {
                        Text("PROJECTS").font(Typeface.cap).foregroundStyle(Palette.muted).padding(.leading, 6)
                        RowGroup {
                            ForEach(Array(summary.projects.enumerated()), id: \.element.name) { index, project in
                                if index > 0 { RowDivider() }
                                NavigationLink(value: Route.project(machine: machine.id, project: project.name)) {
                                    ProjectRow(project: project, dimmed: dimmed, lastAnswered: machine.lastAnswered)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                    if !summary.daemonRunning && !dimmed {
                        Text("Shelbi's daemon isn't running on \(machine.name), so nothing can be changed there until a project is open.")
                            .font(Typeface.sub).foregroundStyle(Palette.muted)
                    }
                } else if !banner {
                    Text("\(machine.name) hasn't sent a summary yet.")
                        .font(Typeface.body).foregroundStyle(Palette.muted)
                }
                Text("MACHINE").font(Typeface.cap).foregroundStyle(Palette.muted).padding(.leading, 6)
                RowGroup {
                    DetailRow(label: "Signed in as", value: "\(machine.user)@\(machine.address) · port \(machine.port)")
                    RowDivider(inset: 16)
                    DetailRow(label: "Reached by", value: machine.reach)
                    if let v = machine.shelbiVersion {
                        RowDivider(inset: 16)
                        DetailRow(label: "Shelbi", value: v)
                    }
                    RowDivider(inset: 16)
                    DetailRow(label: "Host key", value: machine.hostKey, mono: true)
                    if !machine.device.isEmpty {
                        RowDivider(inset: 16)
                        DetailRow(label: "Known there as", value: machine.device, mono: true)
                    }
                    if machine.state != .connected, machine.lastAnswered != nil {
                        RowDivider(inset: 16)
                        DetailRow(label: "Last answered", value: machine.lastAnswered.map { "\(When.clock($0)), \(When.ago($0))" } ?? "")
                    }
                }
            }
            .padding(16)
        }
    }
}

struct DetailRow: View {
    var label: String
    var value: String
    var mono = false
    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(label).font(Typeface.body).foregroundStyle(Palette.loud)
            Spacer(minLength: 12)
            Text(value)
                .font(mono ? Typeface.mono(13) : Typeface.geist(15))
                .foregroundStyle(Palette.muted)
                .multilineTextAlignment(.trailing)
                .textSelection(.enabled)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 13)
    }
}

extension ConnectionState {
    var isBusy: Bool {
        switch self {
        case .connecting, .waitingForApproval: true
        default: false
        }
    }
}
