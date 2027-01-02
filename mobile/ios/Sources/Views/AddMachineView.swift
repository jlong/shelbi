import AVFoundation
import SwiftUI

/// Add Machine: scan the code a machine shows, paste its link, or name a
/// Tailscale SSH machine. Each way ends at the same confirm sheet.
///
/// A pairing link carries a one-time key. It is kept in memory only, never
/// logged or saved, and every text box that held one is cleared after use.
struct AddMachineView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var initialCode: String?

    @State private var sheet: AddSheet?
    @State private var scanError: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    CameraCard(error: scanError) { code in read(code) }
                    (Text("On the machine, choose ")
                        + Text("Settings ▸ Phones ▸ Add Phone").foregroundColor(Palette.loud).fontWeight(.semibold)
                        + Text(", or run:"))
                        .font(Typeface.geist(17))
                        .foregroundStyle(Palette.muted)
                    CommandBox(command: "shelbi remote pair")
                    Button("Enter Details Instead") { sheet = .link }
                        .buttonStyle(.plainTinted)
                    Button("On Tailscale SSH") { sheet = .tailnet }
                        .buttonStyle(LinkButtonStyle())
                        .frame(maxWidth: .infinity)
                }
                .padding(.horizontal, 16)
                .padding(.bottom, 30)
            }
            .background(Palette.canvas)
            .navigationTitle("Add Machine")
            .tint(Palette.loud)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button { dismiss() } label: { Image(systemName: "xmark") }
                        .tint(Palette.loud)
                        .accessibilityLabel("Close")
                }
            }
        }
        .sheet(item: $sheet) { which in
            switch which {
            case .link:
                EnterLinkView { offer in sheet = .confirm(offer) }
            case .tailnet:
                TailnetView(scan: { sheet = nil }, paste: { sheet = .link }) { offer in sheet = .confirm(offer) }
            case .confirm(let offer):
                ConfirmSheet(offer: offer) {
                    sheet = nil
                    model.tab = .projects
                    dismiss()
                }
            }
        }
        .onAppear {
            if let initialCode { read(initialCode) }
        }
    }

    private func read(_ code: String) {
        do {
            scanError = nil
            sheet = .confirm(try model.readCode(code))
        } catch {
            scanError = errorText(error)
        }
    }
}

enum AddSheet: Identifiable, Hashable {
    case link, tailnet
    case confirm(PairingOffer)
    var id: String {
        switch self {
        case .link: "link"
        case .tailnet: "tailnet"
        case .confirm(let o): "confirm-\(o.machine)-\(o.hostKeyFull)"
        }
    }
}

/// The camera, framed, with a line under it. Without a camera (or without
/// permission) it says so and points to the other ways.
struct CameraCard: View {
    var error: String?
    var found: (String) -> Void
    @State private var status = AVCaptureDevice.authorizationStatus(for: .video)

    var body: some View {
        ZStack {
            Color(hex: 0x0b0d12)
            if QRScanner.available && status != .denied && status != .restricted {
                QRScanner(found: found)
            } else {
                VStack(spacing: 10) {
                    Image(systemName: "camera")
                        .font(.system(size: 28))
                        .foregroundStyle(.white.opacity(0.6))
                    Text(QRScanner.available
                         ? "Shelbi Remote can't use the camera. Turn it on in Settings, or enter the details instead."
                         : "There's no camera here. Enter the details instead.")
                        .font(Typeface.geist(15))
                        .foregroundStyle(.white.opacity(0.75))
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 40)
                }
            }
            ScanFrame().stroke(.white, style: StrokeStyle(lineWidth: 4, lineCap: .round)).frame(width: 210, height: 210)
            VStack {
                Spacer()
                Text(error ?? "Point at the code on the machine")
                    .font(Typeface.geist(16, error == nil ? .regular : .medium))
                    .foregroundStyle(error == nil ? Color.white : Color(hex: 0xff66ab))
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 20)
                    .padding(.bottom, 22)
            }
        }
        .frame(height: 430)
        .clipShape(RoundedRectangle(cornerRadius: 28, style: .continuous))
        .task {
            if status == .notDetermined && QRScanner.available {
                _ = await AVCaptureDevice.requestAccess(for: .video)
                status = AVCaptureDevice.authorizationStatus(for: .video)
            }
        }
    }
}

/// Four corner brackets.
struct ScanFrame: Shape {
    func path(in r: CGRect) -> Path {
        let l: CGFloat = 42, c: CGFloat = 22
        var p = Path()
        for (x, y, dx, dy) in [(r.minX, r.minY, 1.0, 1.0), (r.maxX, r.minY, -1.0, 1.0), (r.minX, r.maxY, 1.0, -1.0), (r.maxX, r.maxY, -1.0, -1.0)] {
            p.move(to: CGPoint(x: x, y: y + dy * l))
            p.addLine(to: CGPoint(x: x, y: y + dy * c))
            p.addQuadCurve(to: CGPoint(x: x + dx * c, y: y), control: CGPoint(x: x, y: y))
            p.addLine(to: CGPoint(x: x + dx * l, y: y))
        }
        return p
    }
}

/// Enter Details Instead: one box for the link `shelbi remote pair --url`
/// prints, with a Paste button.
struct EnterLinkView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var next: (PairingOffer) -> Void
    @State private var text = ""
    @State private var error: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("On the machine, run this and copy the link it prints. It works for 10 minutes, once.")
                        .font(Typeface.geist(16))
                        .foregroundStyle(Palette.muted)
                    CommandBox(command: "shelbi remote pair --url")
                    Text("A Tailscale SSH machine's link works here too.")
                        .font(Typeface.sub)
                        .foregroundStyle(Palette.muted)
                    VStack(alignment: .leading, spacing: 8) {
                        Text("PAIRING LINK").font(Typeface.cap).foregroundStyle(Palette.muted)
                        TextField("shelbi-remote://pair?…", text: $text, axis: .vertical)
                            .font(Typeface.mono(14))
                            .lineLimit(3...6)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .keyboardType(.URL)
                            .privacySensitive()
                            .padding(12)
                            .background(Palette.cell, in: RoundedRectangle(cornerRadius: 12))
                            .overlay(RoundedRectangle(cornerRadius: 12).stroke(Palette.divider))
                        HStack {
                            PasteButton(payloadType: String.self) { strings in
                                if let first = strings.first { text = first.trimmingCharacters(in: .whitespacesAndNewlines) }
                            }
                            .buttonBorderShape(.capsule)
                            .tint(Palette.link)
                            Spacer()
                            if !text.isEmpty {
                                Button("Clear") { text = "" }.font(Typeface.geist(15, .medium)).tint(Palette.link)
                            }
                        }
                    }
                    if let error {
                        Label(error, systemImage: "exclamationmark.circle")
                            .font(Typeface.geist(15))
                            .foregroundStyle(Palette.dangerText)
                    }
                    Button("Continue") { read() }
                        .buttonStyle(.primary)
                        .disabled(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                .padding(16)
            }
            .background(Palette.screen)
            .navigationTitle("Enter Details")
            .tint(Palette.loud)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
        }
        .onDisappear { text = "" }
        // A pasted link carries a one-time key: it doesn't outlast the lock.
        .onChange(of: model.lockCount) { text = ""; error = nil }
    }

    private func read() {
        do {
            let offer = try model.readCode(text)
            text = ""
            next(offer)
        } catch {
            self.error = errorText(error)
        }
    }
}

/// On Tailscale SSH: scan or paste first (both carry the host key), and
/// typing the machine's address and user as the fallback.
struct TailnetView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var scan: () -> Void
    var paste: () -> Void
    var next: (PairingOffer) -> Void
    @State private var address = ""
    @State private var user = ""
    @State private var port = "22"
    @State private var error: String?
    @State private var reading = false

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text("Tailscale SSH signs this phone in with your tailnet identity, so no key is added on the machine. The quickest way in is still its code: run shelbi remote pair there and scan it, or paste its link. Both carry the machine's host key.")
                        .font(Typeface.geist(16))
                        .foregroundStyle(Palette.muted)
                    HStack(spacing: 12) {
                        Button { scan() } label: { Label("Scan", systemImage: "qrcode.viewfinder") }
                            .buttonStyle(.primary)
                        Button { paste() } label: { Label("Paste a Link", systemImage: "link") }
                            .buttonStyle(.primary)
                    }
                    Text("OR TYPE ITS DETAILS").font(Typeface.cap).foregroundStyle(Palette.muted).padding(.top, 10)
                    RowGroup {
                        Field(label: "Machine", placeholder: "devbox or devbox.tail4e2a.ts.net", text: $address, keyboard: .URL)
                        RowDivider(inset: 16)
                        Field(label: "User", placeholder: "you", text: $user)
                        RowDivider(inset: 16)
                        Field(label: "Port", placeholder: "22", text: $port, keyboard: .numberPad)
                    }
                    Text("Next, this phone reads the machine's host key and shows it to you to compare with the one on the machine, before it signs in or sends anything.")
                        .font(Typeface.sub)
                        .foregroundStyle(Palette.muted)
                    if let error {
                        Label(error, systemImage: "exclamationmark.circle")
                            .font(Typeface.geist(15)).foregroundStyle(Palette.dangerText)
                    }
                    Button {
                        Task { await read() }
                    } label: {
                        if reading {
                            HStack(spacing: 10) { ProgressView(); Text("Reading its host key…") }
                        } else {
                            Text("Continue")
                        }
                    }
                    .buttonStyle(.primary)
                    .disabled(reading || address.isEmpty || user.isEmpty)
                }
                .padding(16)
            }
            .background(Palette.screen)
            .navigationTitle("On Tailscale SSH")
            .tint(Palette.loud)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") {
                        if reading { model.cancelAdd() }
                        dismiss()
                    }
                }
            }
        }
    }

    private func read() async {
        guard let p = UInt16(port.trimmingCharacters(in: .whitespaces)), p > 0 else {
            error = "The port has to be a number from 1 to 65535."
            return
        }
        reading = true
        defer { reading = false }
        do {
            next(try await model.tailnetOffer(address: address, user: user, port: p))
        } catch {
            self.error = errorText(error)
        }
    }
}

struct Field: View {
    var label: String
    var placeholder: String
    @Binding var text: String
    var keyboard: UIKeyboardType = .default
    var body: some View {
        HStack {
            Text(label).font(Typeface.body).foregroundStyle(Palette.loud).frame(width: 84, alignment: .leading)
            TextField(placeholder, text: $text)
                .font(Typeface.body)
                .keyboardType(keyboard)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 13)
    }
}

/// Add studio? Before anything is written: the machine and user, then what
/// this phone will and won't be able to do there.
struct ConfirmSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    var offer: PairingOffer
    var done: () -> Void
    @State private var adding = false
    @State private var error: String?

    var body: some View {
        ScrollView {
            VStack(spacing: 0) {
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 26))
                    .foregroundStyle(Palette.cyan)
                    .frame(width: 56, height: 56)
                    .background(Palette.primaryFill, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .padding(.top, 28)
                    .padding(.bottom, 16)
                Text(offer.confirmHostKey ? "Check \(offer.machine)'s host key" : "Add \(offer.machine)?")
                    .font(Typeface.geist(24, .bold))
                    .foregroundStyle(Palette.loud)
                    .multilineTextAlignment(.center)
                Text(verbatim: "\(offer.user)@\(offer.address) · port \(offer.port)")
                    .font(Typeface.mono(14))
                    .foregroundStyle(Palette.muted)
                    .padding(.top, 6)
                    .padding(.bottom, 22)

                if offer.confirmHostKey {
                    hostKeyCheck
                } else {
                    facts
                }

                if let error {
                    Label(error, systemImage: "exclamationmark.circle")
                        .font(Typeface.geist(15))
                        .foregroundStyle(Palette.dangerText)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.top, 14)
                }
            }
            .padding(.horizontal, 16)
            .padding(.bottom, 24)
        }
        .background(Palette.screen)
        .presentationDetents(offer.confirmHostKey ? [.large] : [.fraction(0.8), .large])
        .presentationDragIndicator(.visible)
        .interactiveDismissDisabled(adding)
    }

    private var facts: some View {
        VStack(spacing: 16) {
            RowGroup {
                Fact(icon: "checkmark.shield", tint: Palette.green, title: "Host key matches the code",
                     text: "\(offer.hostKey). No fingerprint to check by hand.")
                RowDivider()
                if offer.tailscaleSsh {
                    Fact(icon: "person.badge.key", tint: Palette.cyan, title: "Your tailnet identity",
                         text: "Tailscale SSH signs this phone in as you. No key is added on \(offer.machine).")
                    RowDivider()
                    Fact(icon: "network", tint: Palette.icon, title: "Tailscale's rules apply",
                         text: "Your tailnet's access rules decide what this phone can run there.")
                } else {
                    Fact(icon: "key", tint: Palette.cyan, title: "A key made for this phone",
                         text: model.keysHardwareBacked
                            ? "In the Secure Enclave. It never leaves this phone."
                            : "A software key: this Simulator has no Secure Enclave.")
                    RowDivider()
                    Fact(icon: "apple.terminal", tint: Palette.icon, title: "Only shelbi relay",
                         text: "No port or agent forwarding, no other command.")
                }
            }
            Text("A paired phone can type into \(offer.machine)'s shells, so it has the same power you have there. \(offer.tailscaleSsh ? "Your tailnet's rules decide who can sign in." : "You can remove it any time in Settings ▸ Phones on \(offer.machine).")")
                .font(Typeface.geist(15))
                .foregroundStyle(Palette.muted)
                .frame(maxWidth: .infinity, alignment: .leading)
            if offer.replaces != nil {
                Text("This replaces the \(offer.machine) already on this phone.")
                    .font(Typeface.sub).foregroundStyle(Palette.muted)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            Button { Task { await add() } } label: {
                if adding {
                    HStack(spacing: 10) { ProgressView(); Text(offer.tailscaleSsh ? "Adding…" : "Pairing…") }
                } else {
                    Text("Add Machine")
                }
            }
            .buttonStyle(.primary)
            .disabled(adding)
            .keyboardShortcut(.defaultAction)
        }
    }

    /// A Tailscale SSH machine added by address: the key it presented, to
    /// compare on the machine before anything is sent. Cancel is the default.
    private var hostKeyCheck: some View {
        VStack(alignment: .leading, spacing: 16) {
            RowGroup {
                VStack(alignment: .leading, spacing: 8) {
                    Label("The key \(offer.machine) presented", systemImage: "exclamationmark.shield")
                        .font(Typeface.geist(16, .medium))
                        .foregroundStyle(Palette.yellow)
                    Text(offer.hostKeyKind).font(Typeface.mono(14)).foregroundStyle(Palette.muted)
                    Text(offer.hostKeyFull)
                        .font(Typeface.mono(15, bold: true))
                        .foregroundStyle(Palette.loud)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(16)
            }
            Text("Compare it with the key on \(offer.machine). There, run:")
                .font(Typeface.geist(15)).foregroundStyle(Palette.muted)
            CommandBox(command: "ssh-keygen -lf /etc/ssh/ssh_host_\(keyFile)_key.pub")
            Text("Only go on if the two match. Once added, this phone accepts no other key from \(offer.machine), and a changed one stops the connection.")
                .font(Typeface.geist(15)).foregroundStyle(Palette.muted)
            Button("Cancel") { dismiss() }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(adding)
            Button { Task { await add() } } label: {
                if adding { HStack(spacing: 10) { ProgressView(); Text("Adding…") } } else { Text("The Keys Match, Add It") }
            }
            .buttonStyle(.plainTinted)
            .disabled(adding)
        }
    }

    private var keyFile: String {
        switch offer.hostKeyKind {
        case let k where k.hasPrefix("ecdsa"): "ecdsa"
        case "ssh-rsa", "rsa-sha2-256", "rsa-sha2-512": "rsa"
        default: "ed25519"
        }
    }

    private func add() async {
        adding = true
        error = nil
        do {
            _ = try await model.add(offer)
            adding = false
            done()
        } catch {
            adding = false
            self.error = errorText(error)
        }
    }
}

struct Fact: View {
    var icon: String
    var tint: Color
    var title: String
    var text: String
    var body: some View {
        HStack(alignment: .top, spacing: 14) {
            Image(systemName: icon)
                .font(.system(size: 16))
                .foregroundStyle(tint)
                .frame(width: 36, height: 36)
                .background(tint.opacity(0.16), in: Circle())
            VStack(alignment: .leading, spacing: 3) {
                Text(title).font(Typeface.geist(17, .medium)).foregroundStyle(Palette.loud)
                Text(text).font(Typeface.geist(15)).foregroundStyle(Palette.muted).fixedSize(horizontal: false, vertical: true)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 14)
    }
}
