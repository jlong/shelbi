import SwiftUI

/// Needs You, for now: each machine's connection and how many things wait
/// on you there. The list of what needs you comes with `rm-ios-home`.
struct NeedsYouView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    ForEach(model.machines.filter { $0.state.isBusy }, id: \.id) { machine in
                        ConnectingBanner(machine: machine)
                    }
                    if model.machines.isEmpty {
                        Text("Add a machine in Projects, and what needs you on it shows here.")
                            .font(Typeface.body).foregroundStyle(Palette.muted)
                            .padding(.top, 20)
                    } else {
                        RowGroup {
                            ForEach(Array(model.machines.enumerated()), id: \.element.id) { index, machine in
                                if index > 0 { RowDivider() }
                                NavigationLink(value: Route.machine(machine.id)) {
                                    WaitingRow(machine: machine)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        Text("Approvals, questions and reviews open here in a later version of Shelbi Remote.")
                            .font(Typeface.sub).foregroundStyle(Palette.muted)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
            }
            .background(Palette.screen)
            .navigationTitle("Needs You")
            .tint(Palette.loud)
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .machine(let id): MachineScreen(id: id)
                case .project(let machine, let project): ProjectScreen(machineID: machine, name: project)
                }
            }
        }
    }
}

private struct WaitingRow: View {
    var machine: MachineView

    var body: some View {
        HStack(spacing: 14) {
            Image(systemName: machine.systemImage)
                .font(.system(size: 17))
                .foregroundStyle(Palette.icon)
                .frame(width: 44, height: 44)
                .background(Palette.fill, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            VStack(alignment: .leading, spacing: 3) {
                Text(machine.name).font(Typeface.geist(18, .medium)).foregroundStyle(Palette.loud)
                Text(line).font(Typeface.geist(15)).foregroundStyle(Palette.muted).lineLimit(1)
            }
            Spacer(minLength: 8)
            if let n = machine.summary?.needsYou, n > 0 {
                Text("\(n)")
                    .font(Typeface.geist(14, .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 9).padding(.vertical, 3)
                    .background(Palette.badge, in: Capsule())
            }
            Image(systemName: "chevron.right").font(.system(size: 14, weight: .semibold)).foregroundStyle(Palette.icon)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .contentShape(Rectangle())
    }

    private var line: String {
        let n = machine.summary?.needsYou ?? 0
        let what = n == 0 ? "Nothing needs you" : "\(n) thing\(n == 1 ? "" : "s") need\(n == 1 ? "s" : "") you"
        if machine.isConnected { return what }
        if let at = machine.summary?.at { return "\(what) at \(When.clock(at))" }
        return "Not connected"
    }
}
