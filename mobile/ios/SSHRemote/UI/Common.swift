import SwiftUI

extension Color {
    // The colours of the desktop client (crates/client/src/theme.rs).
    static let brand = Color(light: 0x0284C7, dark: 0x3FD3E8)
    static let info = Color(light: 0xD6ECF8, dark: 0x1C4A5C)
    static let problem = Color(light: 0xFBE3E3, dark: 0x4A1F26)
    static let onProblem = Color(light: 0x7A1717, dark: 0xFFD9D9)
    /// Marks a running session.
    static let running = Color(light: 0x2BB568, dark: 0x2BB568)

    private init(light: UInt32, dark: UInt32) {
        self.init(UIColor { UIColor(rgb: $0.userInterfaceStyle == .dark ? dark : light) })
    }
}

private extension UIColor {
    convenience init(rgb: UInt32) {
        let part = { (shift: UInt32) in CGFloat(rgb >> shift & 0xFF) / 255 }
        self.init(red: part(16), green: part(8), blue: part(0), alpha: 1)
    }
}

/// A message with buttons next to it.
struct Banner<Actions: View>: View {
    let text: String
    var isError = false
    @ViewBuilder var actions: Actions

    var body: some View {
        HStack(spacing: 12) {
            Text(text).font(.subheadline).frame(maxWidth: .infinity, alignment: .leading)
            actions.font(.subheadline.bold()).buttonStyle(.borderless)
        }
        .foregroundStyle(isError ? Color.onProblem : .primary)
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(isError ? Color.problem : .info, in: RoundedRectangle(cornerRadius: 10))
    }
}

extension Banner where Actions == EmptyView {
    init(_ text: String, isError: Bool = false) {
        self.init(text: text, isError: isError) { EmptyView() }
    }
}

extension Binding {
    /// For a dialog about an item, which is forgotten when the dialog closes.
    func isPresent<Item>() -> Binding<Bool> where Value == Item? {
        Binding<Bool>(get: { wrappedValue != nil }, set: { if !$0 { wrappedValue = nil } })
    }
}

/// The share sheet of the system.
struct ShareSheet: UIViewControllerRepresentable {
    let text: String

    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [text], applicationActivities: nil)
    }

    func updateUIViewController(_ controller: UIActivityViewController, context: Context) {}
}
