import SwiftUI

struct HostListView: View {
    @EnvironmentObject private var app: AppModel
    @EnvironmentObject private var hosts: HostStore
    @State private var removing: Host?

    var body: some View {
        List {
            if let problem = app.problem {
                Banner(problem, isError: true).listRowBackground(Color.clear).listRowInsets(EdgeInsets())
            }
            if hosts.hosts.isEmpty { introduction }
            ForEach(hosts.hosts) { host in
                HostRow(host: host, onRemove: { removing = host })
            }
            Button("添加电脑") { app.show(.editHost(nil)) }
        }
        .navigationTitle("SSHRemote")
        .toolbar { Button("开源许可") { app.show(.licenses) } }
        .alert("删除“\(removing?.title ?? "")”？", isPresented: $removing.isPresent(), presenting: removing) { host in
            Button("删除", role: .destructive) { app.removeHost(host) }
            Button("取消", role: .cancel) {}
        } message: { _ in
            Text("这台手机上保存的密钥和密码会一起删除。电脑上的会话不受影响。")
        }
    }

    private var introduction: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("在手机上查看和操作电脑里的 Claude Code 会话和终端。")
            Text("电脑需要是 Mac，装好 SSHRemote 0.4.0 以上并启用被控，在系统设置里打开“远程登录”。手机要能访问这台电脑，不在同一个网络时先连上 VPN。")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
    }
}

private struct HostRow: View {
    @EnvironmentObject private var app: AppModel
    let host: Host
    let onRemove: () -> Void

    var body: some View {
        HStack {
            Button { app.openHost(host) } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.title).font(.headline).foregroundStyle(.primary)
                    Text("\(host.user)@\(host.address)\(host.port == Host.defaultPort ? "" : ":\(host.port)")")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                }
                .lineLimit(1)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("连接")
            Menu {
                Button("修改") { app.show(.editHost(host.id)) }
                Button("删除", role: .destructive, action: onRemove)
            } label: {
                Image(systemName: "ellipsis.circle").imageScale(.large).frame(width: 44, height: 44)
            }
            .accessibilityLabel("修改或删除“\(host.title)”")
        }
        .swipeActions {
            Button("删除", action: onRemove).tint(.red)
            Button("修改") { app.show(.editHost(host.id)) }
        }
    }
}
