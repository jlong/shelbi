import SwiftUI
import UIKit

/// The desktop's color roles (desktop/src/theme/palette.rs), as the designs
/// use them, in dark and light.
enum Palette {
    static let canvas = dynamic(dark: 0x1e2330, light: 0xffffff)
    /// The screen behind grouped rows: the canvas in dark, the sidebar tint in
    /// light.
    static let screen = dynamic(dark: 0x1e2330, light: 0xf3f4f8)
    /// Grouped rows.
    static let cell = dynamic(dark: 0x2c3140, light: 0xffffff)
    static let loud = dynamic(dark: 0xf2f3f7, light: 0x020303)
    static let fg = dynamic(dark: 0xf2f3f7, light: 0x020303, darkAlpha: 0.85, lightAlpha: 0.70)
    static let muted = dynamic(dark: 0xf2f3f7, light: 0x444c65, darkAlpha: 0.55, lightAlpha: 0.62)
    static let icon = dynamic(dark: 0xacb4cf, light: 0x7b85a7, darkAlpha: 0.9, lightAlpha: 0.9)
    static let fill = dynamic(dark: 0xacb4cf, light: 0xacb4cf, darkAlpha: 0.18, lightAlpha: 0.2)
    static let divider = dynamic(dark: 0xacb4cf, light: 0xacb4cf, darkAlpha: 0.12, lightAlpha: 0.28)
    static let ring = dynamic(dark: 0xacb4cf, light: 0x0a1e51, darkAlpha: 0.10, lightAlpha: 0.06)
    /// `icon/select`: cyan in dark, pink in light, as on the desktop.
    static let accent = dynamic(dark: 0x62cdf6, light: 0xf21478)
    static let link = dynamic(dark: 0x30c6ff, light: 0x1989c4)
    static let primaryFill = dynamic(dark: 0x62cdf6, light: 0x62cdf6, darkAlpha: 0.18, lightAlpha: 0.16)
    static let primaryText = dynamic(dark: 0xb0e6fb, light: 0x1989c4)
    static let successFill = dynamic(dark: 0x5ac351, light: 0x5ac351, darkAlpha: 0.18, lightAlpha: 0.16)
    static let successText = dynamic(dark: 0x86d580, light: 0x00753d)
    static let dangerFill = dynamic(dark: 0xf21478, light: 0xf21478, darkAlpha: 0.18, lightAlpha: 0.12)
    static let dangerText = dynamic(dark: 0xff66ab, light: 0xb40041)
    static let cyan = dynamic(dark: 0x62cdf6, light: 0x31ade9)
    static let green = dynamic(dark: 0x31d924, light: 0x5ac351)
    static let yellow = dynamic(dark: 0xffdd64, light: 0xe0a800)
    static let red = dynamic(dark: 0xff66ab, light: 0xf21478)
    static let textGreen = dynamic(dark: 0x31d924, light: 0x00753d)
    static let zenFill = dynamic(dark: 0x5ac351, light: 0x5ac351, darkAlpha: 0.35, lightAlpha: 0.16)
    static let badge = Color(hex: 0xf21478)
    static let codeBackground = dynamic(dark: 0x303030, light: 0xececec)
    static let codeText = dynamic(dark: 0xd0d0d0, light: 0x1a1a1a)

    static func dynamic(dark: UInt32, light: UInt32, darkAlpha: CGFloat = 1, lightAlpha: CGFloat = 1) -> Color {
        Color(UIColor { traits in
            traits.userInterfaceStyle == .dark
                ? UIColor(hex: dark, alpha: darkAlpha)
                : UIColor(hex: light, alpha: lightAlpha)
        })
    }
}

extension UIColor {
    convenience init(hex: UInt32, alpha: CGFloat = 1) {
        self.init(
            red: CGFloat((hex >> 16) & 0xff) / 255,
            green: CGFloat((hex >> 8) & 0xff) / 255,
            blue: CGFloat(hex & 0xff) / 255,
            alpha: alpha)
    }
}

extension Color {
    init(hex: UInt32) { self.init(UIColor(hex: hex)) }
}

/// Geist and Geist Mono, the desktop's fonts, a size up for touch.
enum Typeface {
    static func geist(_ size: CGFloat, _ weight: Font.Weight = .regular, relativeTo style: Font.TextStyle = .body) -> Font {
        let name: String
        switch weight {
        case .bold, .heavy, .black: name = "Geist-Bold"
        case .semibold: name = "Geist-SemiBold"
        case .medium: name = "Geist-Medium"
        default: name = "Geist-Regular"
        }
        return .custom(name, size: size, relativeTo: style)
    }

    static func mono(_ size: CGFloat, bold: Bool = false) -> Font {
        .custom(bold ? "GeistMono-Bold" : "GeistMono-Regular", size: size, relativeTo: .body)
    }

    static let largeTitle = geist(32, .bold, relativeTo: .largeTitle)
    static let title = geist(17, .semibold, relativeTo: .headline)
    static let heading = geist(22, .bold, relativeTo: .title2)
    static let body = geist(16)
    static let bodyMedium = geist(16, .medium)
    static let sub = geist(14, relativeTo: .subheadline)
    static let cap = geist(12, .semibold, relativeTo: .caption)
}

/// The desktop's tinted buttons: Primary (cyan), Success (green), Danger
/// (pink), and plain.
struct TintedButtonStyle: ButtonStyle {
    enum Kind { case primary, success, danger, plain }
    var kind: Kind = .primary
    var large = true

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(large ? Typeface.geist(17, .semibold) : Typeface.geist(15, .medium))
            .foregroundStyle(foreground)
            .frame(maxWidth: large ? .infinity : nil)
            .padding(.vertical, large ? 16 : 8)
            .padding(.horizontal, large ? 20 : 14)
            .background(background, in: Capsule())
            .opacity(configuration.isPressed ? 0.7 : 1)
    }

    private var foreground: Color {
        switch kind {
        case .primary: Palette.primaryText
        case .success: Palette.successText
        case .danger: Palette.dangerText
        case .plain: Palette.loud
        }
    }

    private var background: Color {
        switch kind {
        case .primary: Palette.primaryFill
        case .success: Palette.successFill
        case .danger: Palette.dangerFill
        case .plain: Palette.fill
        }
    }
}

extension ButtonStyle where Self == TintedButtonStyle {
    static var primary: TintedButtonStyle { TintedButtonStyle(kind: .primary) }
    static var success: TintedButtonStyle { TintedButtonStyle(kind: .success) }
    static var danger: TintedButtonStyle { TintedButtonStyle(kind: .danger) }
    static var plainTinted: TintedButtonStyle { TintedButtonStyle(kind: .plain) }
}

/// A link-colored text button.
struct LinkButtonStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(Typeface.geist(17, .semibold))
            .foregroundStyle(Palette.link)
            .padding(.vertical, 10)
            .opacity(configuration.isPressed ? 0.6 : 1)
    }
}

/// A small status pill: Connected, Asleep, Zen.
struct Pill: View {
    enum Tone { case green, neutral, yellow, red, cyan }
    var text: String
    var systemImage: String? = nil
    var tone: Tone = .neutral

    var body: some View {
        HStack(spacing: 5) {
            if let systemImage { Image(systemName: systemImage).font(.system(size: 12, weight: .semibold)) }
            Text(text)
        }
        .font(Typeface.geist(13, .medium))
        .foregroundStyle(foreground)
        .padding(.horizontal, 10)
        .padding(.vertical, 4)
        .background(background, in: Capsule())
    }

    private var foreground: Color {
        switch tone {
        case .green: Palette.textGreen
        case .neutral: Palette.fg
        case .yellow: Palette.yellow
        case .red: Palette.dangerText
        case .cyan: Palette.primaryText
        }
    }

    private var background: Color {
        switch tone {
        case .green: Palette.zenFill
        case .neutral: Palette.fill
        case .yellow: Palette.yellow.opacity(0.18)
        case .red: Palette.dangerFill
        case .cyan: Palette.primaryFill
        }
    }
}

/// A group of rows on a raised surface, as the designs draw them.
struct RowGroup<Content: View>: View {
    @ViewBuilder var content: Content
    var body: some View {
        VStack(spacing: 0) { content }
            .background(Palette.cell, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 22, style: .continuous).stroke(Palette.ring, lineWidth: 1))
    }
}

/// Monospaced text in a box with a copy button: a command to run.
struct CommandBox: View {
    var command: String
    @State private var copied = false

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            Text(command)
                .font(Typeface.mono(15))
                .foregroundStyle(Palette.codeText)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
            Button {
                UIPasteboard.general.string = command
                copied = true
                Task { try? await Task.sleep(for: .seconds(1.5)); copied = false }
            } label: {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
                    .font(.system(size: 17))
                    .foregroundStyle(Palette.icon)
            }
            .accessibilityLabel(copied ? "Copied" : "Copy \(command)")
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 12)
        .background(Palette.codeBackground, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }
}

/// A round glass button for the navigation bar (close, back, more, add).
struct RoundButton: View {
    var systemImage: String
    var label: String
    var action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: systemImage)
                .font(.system(size: 18, weight: .medium))
                .foregroundStyle(Palette.loud)
                .frame(width: 44, height: 44)
        }
        .accessibilityLabel(label)
    }
}
