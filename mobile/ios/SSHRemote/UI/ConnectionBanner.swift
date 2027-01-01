import SwiftUI

/// Tells about a connection that is not there, and what the host reported.
struct StatusBanners: View {
    @EnvironmentObject private var app: AppModel
    @ObservedObject var controller: HostController

    var body: some View {
        switch controller.connection {
        case .connected: EmptyView()
        case .connecting: Banner("正在连接…")
        case .reconnecting(let reason):
            Banner("重连中…（\(reason)）")
            if mayLackLocalNetwork(reason) { localNetworkHint }
        case .failed(let failure, let reason):
            Banner(text: reason, isError: true) {
                if failure == .authFailed || failure == .hostKeyMismatch {
                    Button("修改") { app.show(.editHost(controller.host.id)) }
                }
                Button("重试", action: controller.connect)
            }
        }
        if let error = controller.error {
            Banner(text: error, isError: true) { Button("知道了", action: controller.dismissError) }
        }
        if let news = controller.news {
            Banner(text: news) { Button("知道了", action: controller.dismissNews) }
        }
    }

    /// There is no way to ask for the state of the permission. Without it,
    /// computers in the same network cannot be reached (`EHOSTUNREACH`).
    private func mayLackLocalNetwork(_ reason: String) -> Bool { reason.contains("os error 65") }

    private var localNetworkHint: some View {
        Banner(text: "同一个局域网里的电脑连不上时，请确认系统设置里允许了 SSHRemote 使用“本地网络”。通过 VPN 连接不受影响。") {
            Button("去设置") {
                if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
            }
        }
    }
}

extension View {
    /// Questions and reports that need an answer, whatever screen of the host is shown.
    func hostDialogs(_ controller: HostController, active: Bool = true) -> some View {
        let asking = Binding(get: { active && controller.unknownHostKey != nil }, set: { _ in })
        let telling = Binding(get: { active && controller.homeless != nil }, set: { _ in })
        return alert("第一次连接这台电脑", isPresented: asking) {
            Button("信任并连接") { controller.trustHost(true) }
            Button("取消", role: .cancel) { controller.trustHost(false) }
        } message: {
            Text("""
                请核对主机指纹，和电脑上显示的一致再继续：

                \(controller.unknownHostKey ?? "")

                在电脑的终端里执行 ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub 可以看到指纹。
                """)
        }
        .alert("会话已关闭", isPresented: telling) {
            Button("复制") {
                UIPasteboard.general.string = controller.homeless
                controller.dismissHomeless()
            }
            Button("不用了", role: .cancel, action: controller.dismissHomeless)
        } message: {
            Text("这段内容可能没有发出：\n\((controller.homeless ?? "").prefix(300))")
        }
    }
}
