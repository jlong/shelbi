import SwiftUI

enum Route: Hashable {
    case machine(String)
    case project(machine: String, project: String)
}

/// Projects under their machines, each machine with its connection and how
/// it is reached. Add Machine is here and in the navigation bar.
struct ProjectsView: View {
    @Environment(AppModel.self) private var model
    @State private var adding = false

    var body: some View {
        @Bindable var model = model
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 26) {
                    if let error = model.startError {
                        Text(error).font(Typeface.sub).foregroundStyle(Palette.dangerText)
                    }
                    if model.machines.isEmpty {
                        NoMachines { adding = true }
                    } else {
                        ForEach(model.machines, id: \.id) { machine in
                            MachineSection(machine: machine)
                        }
                        Button { adding = true } label: {
                            Label("Add Machine", systemImage: "plus")
                        }
                        .buttonStyle(.primary)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 40)
            }
            .background(Palette.screen)
            .navigationTitle("Projects")
            .tint(Palette.loud)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button { adding = true } label: { Image(systemName: "plus") }
                        .tint(Palette.loud)
                        .accessibilityLabel("Add Machine")
                }
            }
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .machine(let id): MachineScreen(id: id)
                case .project(let machine, let project): ProjectScreen(machineID: machine, name: project)
                }
            }
        }
        .fullScreenCover(isPresented: $adding) {
            AddMachineView(initialCode: nil)
        }
        .fullScreenCover(item: Binding(
            get: { model.openedCode.map(OpenedCode.init) },
            set: { model.openedCode = $0?.code }
        )) { opened in
            AddMachineView(initialCode: opened.code)
        }
    }
}

private struct OpenedCode: Identifiable {
    var code: String
    var id: String { "opened" }
}

/// One machine: its header, then its projects (or why there are none).
struct MachineSection: View {
    var machine: MachineView

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            NavigationLink(value: Route.machine(machine.id)) {
                HStack(spacing: 10) {
                    Image(systemName: machine.systemImage)
                        .font(.system(size: 15))
                        .foregroundStyle(Palette.icon)
                    Text(machine.name.uppercased())
                        .font(Typeface.geist(15, .semibold))
                        .foregroundStyle(Palette.loud)
                        .lineLimit(1)
                    StatusPill(machine: machine)
                    Spacer(minLength: 6)
                    Text(machine.reachLine)
                        .font(Typeface.geist(14))
                        .foregroundStyle(Palette.muted)
                        .lineLimit(1)
                }
                .padding(.horizontal, 6)
            }
            .buttonStyle(.plain)
            .accessibilityHint("Shows \(machine.name)'s connection")

            RowGroup {
                if machine.hasProblem || machine.projects.isEmpty {
                    NavigationLink(value: Route.machine(machine.id)) {
                        MachineNotice(machine: machine)
                    }
                    .buttonStyle(.plain)
                } else {
                    ForEach(Array(machine.projects.enumerated()), id: \.element.name) { index, project in
                        if index > 0 { RowDivider() }
                        NavigationLink(value: Route.project(machine: machine.id, project: project.name)) {
                            ProjectRow(project: project, dimmed: !machine.isConnected, lastAnswered: machine.lastAnswered)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        }
    }
}

/// The one row a machine shows when it has no projects to list: why.
struct MachineNotice: View {
    var machine: MachineView

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: icon)
                .font(.system(size: 18))
                .foregroundStyle(tint)
                .frame(width: 44, height: 44)
                .background(tint.opacity(0.15), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(Typeface.geist(17, .medium)).foregroundStyle(Palette.loud)
                Text(subtitle).font(Typeface.geist(15)).foregroundStyle(Palette.muted).lineLimit(2)
            }
            Spacer(minLength: 8)
            Image(systemName: "chevron.right").font(.system(size: 14, weight: .semibold)).foregroundStyle(Palette.icon)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
    }

    private var icon: String {
        switch machine.state {
        case .tooOld: "arrow.down.to.line"
        case .removed: "key"
        case .wrongHostKey: "exclamationmark.shield"
        case .denied: "hand.raised"
        case .unavailable: "exclamationmark.triangle"
        case .asleep: "moon"
        case .connecting, .waitingForApproval: "antenna.radiowaves.left.and.right"
        default: "folder"
        }
    }

    private var tint: Color {
        switch machine.state {
        case .tooOld: Palette.yellow
        case .removed, .wrongHostKey, .denied, .unavailable: Palette.red
        default: Palette.icon
        }
    }

    private var title: String {
        switch machine.state {
        case .tooOld: "Shelbi there needs an update"
        case .removed: "This phone was removed there"
        case .wrongHostKey: "Its host key changed"
        case .denied: "Tailscale SSH turned this phone away"
        case .unavailable(let title, _): title
        case .asleep: "\(machine.name) is asleep"
        case .waitingForApproval: "Waiting for your approval"
        case .connecting: "Connecting…"
        case .connected: "No projects yet"
        case .idle: "Not connected"
        }
    }

    private var subtitle: String {
        switch machine.state {
        case .connected: "Open a project on \(machine.name) and it shows here."
        case .asleep: machine.lastAnswered.map { "Last answered at \(When.clock($0))" } ?? "It hasn't answered yet"
        default: "Tap for details"
        }
    }
}

/// Projects with no machine yet.
struct NoMachines: View {
    var add: () -> Void

    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: "desktopcomputer")
                .font(.system(size: 30))
                .foregroundStyle(Palette.cyan)
                .frame(width: 72, height: 72)
                .background(Palette.primaryFill, in: Circle())
                .padding(.top, 60)
            Text("Add your first machine")
                .font(Typeface.heading)
                .foregroundStyle(Palette.loud)
            Text("Shelbi Remote connects to Shelbi on your own machines over SSH. On a machine, choose Settings ▸ Phones ▸ Add Phone, or run shelbi remote pair, and scan the code.")
                .font(Typeface.geist(16))
                .foregroundStyle(Palette.muted)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 12)
            Button(action: add) { Label("Add Machine", systemImage: "plus") }
                .buttonStyle(.primary)
                .padding(.top, 8)
        }
        .frame(maxWidth: .infinity)
    }
}

/// A project, for now: its counts from the machine's summary. Its sessions,
/// board and agents come with the home screens (`rm-ios-home`).
struct ProjectScreen: View {
    @Environment(AppModel.self) private var model
    var machineID: String
    var name: String

    var body: some View {
        let machine = model.machine(machineID)
        let project = machine?.projects.first { $0.name == name }
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                if let machine, machine.state != .connected, let at = machine.summary?.at {
                    Text("From what \(machine.name) sent at \(When.clock(at)).")
                        .font(Typeface.sub).foregroundStyle(Palette.muted)
                }
                if let project {
                    RowGroup {
                        CountRow(label: "Need you", value: project.needsYou)
                        RowDivider(inset: 16)
                        CountRow(label: "Agents working", value: project.working)
                        RowDivider(inset: 16)
                        CountRow(label: "In review", value: project.inReview)
                        RowDivider(inset: 16)
                        CountRow(label: "Jobs running", value: project.runningJobs)
                    }
                    Text("Its chat, issues, agents and jobs open here in a later version of Shelbi Remote.")
                        .font(Typeface.sub)
                        .foregroundStyle(Palette.muted)
                } else {
                    Text("\(name) isn't on \(machine?.name ?? "that machine") any more.")
                        .font(Typeface.body).foregroundStyle(Palette.muted)
                }
            }
            .padding(16)
        }
        .background(Palette.screen)
        .navigationTitle(project?.label ?? name)
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct CountRow: View {
    var label: String
    var value: UInt32
    var body: some View {
        HStack {
            Text(label).font(Typeface.body).foregroundStyle(Palette.loud)
            Spacer()
            Text(verbatim: "\(value)").font(Typeface.geist(16, .medium)).foregroundStyle(Palette.muted).monospacedDigit()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
    }
}
