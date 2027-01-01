import SwiftUI

struct SessionView: View {
    @EnvironmentObject private var app: AppModel
    @ObservedObject var controller: HostController
    @ObservedObject var session: OpenSession
    /// The title makes way for the terminal while the keyboard is open in landscape.
    @Environment(\.verticalSizeClass) private var height
    @State private var keyboardShown = false

    private var info: SessionInfo? { controller.session(session.id) }
    private var running: Bool { info?.running == true }

    var body: some View {
        VStack(spacing: 0) {
            VStack(spacing: 6) {
                StatusBanners(controller: controller)
                if info != nil && !running {
                    Banner(text: "会话已结束") {
                        Button("恢复") { controller.restart(session.id) }.disabled(!controller.connected || controller.creating)
                    }
                }
            }
            .padding(.horizontal, 8)
            TerminalPane(session: session) { app.zoom($0) }
                // A restarted session has a new terminal.
                .id(ObjectIdentifier(session))
            if let notice = controller.notice {
                Banner(text: notice) { Button("知道了", action: controller.dismissNotice) }.padding(8)
            }
            QuickKeys(enabled: running && session.live, keyboardShown: keyboardShown, onPress: controller.press)
            InputBar(text: Binding(get: { controller.draft }, set: controller.write), onSend: controller.submit)
        }
        .navigationBarTitleDisplayMode(.inline)
        .toolbar { ToolbarItem(placement: .principal) { title } }
        .toolbar(height == .compact && keyboardShown ? .hidden : .visible, for: .navigationBar)
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in keyboardShown = true }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in keyboardShown = false }
    }

    private var title: some View {
        VStack(spacing: 0) {
            Text(info?.title ?? "").font(.subheadline.bold())
            Text(info.map { shorten($0.cwd, controller.home) } ?? "").font(.caption2).foregroundStyle(.secondary)
        }
        .lineLimit(1)
    }
}

/// The terminal of a session. `onZoom` changes the font size by a step.
private struct TerminalPane: UIViewRepresentable {
    let session: OpenSession
    let onZoom: (Int) -> Void

    func makeUIView(context: Context) -> RemoteTerminal { session.terminal }

    func updateUIView(_ terminal: RemoteTerminal, context: Context) { terminal.onZoom = onZoom }
}

private struct QuickKeys: View {
    let enabled: Bool
    let keyboardShown: Bool
    let onPress: (QuickKey) -> Void

    var body: some View {
        HStack(spacing: 0) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    ForEach(QuickKey.allCases, id: \.self) { key in
                        Button(key.label) { onPress(key) }
                            .font(.subheadline.weight(.medium))
                            .padding(.horizontal, 10)
                            .frame(minWidth: 42, minHeight: 38)
                            .background(Color(.secondarySystemFill), in: RoundedRectangle(cornerRadius: 8))
                    }
                }
                .padding(.horizontal, 8)
            }
            .buttonStyle(.plain)
            .disabled(!enabled)
            .opacity(enabled ? 1 : 0.4)
            if keyboardShown {
                Button(action: hideKeyboard) {
                    Image(systemName: "keyboard.chevron.compact.down").frame(width: 44, height: 38)
                }
                .accessibilityLabel("收起键盘")
            }
        }
        .padding(.vertical, 4)
    }

    private func hideKeyboard() {
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes { scene.keyWindow?.endEditing(true) }
    }
}

private struct InputBar: View {
    @Binding var text: String
    let onSend: () -> Void

    var body: some View {
        HStack(alignment: .bottom, spacing: 4) {
            TextField("输入内容，可用键盘的语音输入", text: $text, axis: .vertical)
                .lineLimit(1...5)
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Color(.secondarySystemFill), in: RoundedRectangle(cornerRadius: 12))
                .accessibilityIdentifier("input")
            Button(action: onSend) {
                Image(systemName: "arrow.up.circle.fill").font(.title).frame(width: 44, height: 42)
            }
            .disabled(text.allSatisfy(\.isWhitespace))
            .accessibilityLabel("发送")
        }
        .padding(.leading, 8)
        .padding(.trailing, 2)
        .padding(.bottom, 4)
    }
}
