import SwiftUI

/// You: the app lock, this phone's machines, and the app's version.
struct YouView: View {
    @Environment(AppModel.self) private var model
    @State private var removing: MachineView?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text("SECURITY").font(Typeface.cap).foregroundStyle(Palette.muted).padding(.leading, 6)
                    RowGroup {
                        Toggle(isOn: Binding(get: { model.lockEnabled }, set: { model.setLockEnabled($0) })) {
                            VStack(alignment: .leading, spacing: 3) {
                                Text("App Lock").font(Typeface.body).foregroundStyle(Palette.loud)
                                Text("Ask for \(model.biometryName) or the passcode when Shelbi Remote opens.")
                                    .font(Typeface.sub).foregroundStyle(Palette.muted)
                            }
                        }
                        .tint(Palette.green)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 12)
                    }
                    if let why = model.lockUnavailable {
                        Text(why).font(Typeface.sub).foregroundStyle(Palette.dangerText).padding(.leading, 6)
                    }
                    Text(model.keysHardwareBacked
                         ? "Each machine's key is made in this iPhone's Secure Enclave and can't leave it."
                         : "This is a Simulator, with no Secure Enclave: its keys are software keys.")
                        .font(Typeface.sub).foregroundStyle(Palette.muted).padding(.horizontal, 6)

                    Text("MACHINES").font(Typeface.cap).foregroundStyle(Palette.muted).padding(.leading, 6).padding(.top, 18)
                    RowGroup {
                        if model.machines.isEmpty {
                            Text("None yet").font(Typeface.body).foregroundStyle(Palette.muted)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(16)
                        }
                        ForEach(Array(model.machines.enumerated()), id: \.element.id) { index, machine in
                            if index > 0 { RowDivider(inset: 16) }
                            HStack {
                                VStack(alignment: .leading, spacing: 3) {
                                    Text(machine.name).font(Typeface.body).foregroundStyle(Palette.loud)
                                    Text("\(machine.user)@\(machine.address) · \(machine.reach)")
                                        .font(Typeface.sub).foregroundStyle(Palette.muted).lineLimit(1)
                                }
                                Spacer()
                                Button("Remove") { removing = machine }
                                    .buttonStyle(TintedButtonStyle(kind: .danger, large: false))
                            }
                            .padding(.horizontal, 16)
                            .padding(.vertical, 12)
                        }
                    }

                    Text("Shelbi Remote \(AppModel.appVersion)")
                        .font(Typeface.sub).foregroundStyle(Palette.muted)
                        .frame(maxWidth: .infinity)
                        .padding(.top, 24)
                }
                .padding(16)
            }
            .background(Palette.screen)
            .navigationTitle("You")
            .tint(Palette.loud)
            .confirmationDialog(
                "Remove \(removing?.name ?? "")?",
                isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
                titleVisibility: .visible, presenting: removing
            ) { machine in
                Button("Remove \(machine.name)", role: .destructive) { model.remove(machine.id) }
            } message: { machine in
                Text("This phone forgets \(machine.name) and deletes its key for it. To take the phone off \(machine.name) too, remove it there in Settings ▸ Phones.")
            }
        }
    }
}
