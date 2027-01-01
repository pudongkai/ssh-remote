import SwiftUI

struct SessionListView: View {
    @ObservedObject var controller: HostController
    @State private var closing: SessionInfo?
    @State private var resuming: HistoryItem?

    var body: some View {
        List {
            Section { StatusBanners(controller: controller) }
                .listRowBackground(Color.clear)
                .listRowInsets(EdgeInsets(top: 4, leading: 0, bottom: 4, trailing: 0))
                .listRowSeparator(.hidden)
            Section {
                Button("新建 Claude 会话", action: controller.chooseDirectory)
                Button("新建终端") { controller.create(.shell, controller.home) }
            }
            .disabled(!controller.connected || controller.creating)
            sessions
            history
        }
        .navigationTitle(controller.host.title)
        .navigationBarTitleDisplayMode(.inline)
        .sheet(isPresented: Binding(get: { controller.choosing }, set: { if !$0 { controller.cancelChoosing() } })) {
            NewClaudeView(controller: controller)
        }
        .alert("结束“\(closing?.title ?? "")”？", isPresented: $closing.isPresent(), presenting: closing) { session in
            Button("结束会话", role: .destructive) { controller.endSession(session.id) }
            Button("取消", role: .cancel) {}
        } message: { session in
            Text(session.kind == .claude ? "会话里正在运行的程序会停止。对话留在“Claude 历史会话”里，之后可以恢复。" : "终端里正在运行的程序会停止。")
        }
        .alert("恢复这个会话？", isPresented: $resuming.isPresent(), presenting: resuming) { item in
            Button("恢复") { controller.create(.claude, item.cwd, resume: item.claudeSessionId) }
            Button("取消", role: .cancel) {}
        } message: { item in
            Text("\(item.title.prefix(100))\n\n如果这个会话还在别的终端里运行，请先在那边关掉，否则两边会同时写同一份记录。")
        }
    }

    @ViewBuilder private var sessions: some View {
        let running = controller.sessions.reversed().filter(\.running)
        let finished = controller.sessions.reversed().filter { !$0.running }
        Section("运行中") {
            if running.isEmpty { Text("还没有会话").foregroundStyle(.secondary) }
            ForEach(running, id: \.id, content: row)
        }
        if !finished.isEmpty {
            Section("已结束") { ForEach(finished, id: \.id, content: row) }
        }
    }

    private func row(_ session: SessionInfo) -> some View {
        SessionRow(controller: controller, session: session) {
            if session.running { closing = session } else { controller.endSession(session.id) }
        }
    }

    private var history: some View {
        Section {
            if controller.history.isEmpty { Text("最近 30 天没有记录").foregroundStyle(.secondary) }
            ForEach(controller.history, id: \.claudeSessionId) { item in
                Button {
                    if let active = item.activeSession { controller.openSession(active) } else { resuming = item }
                } label: {
                    let age = age(Int64(Date.now.timeIntervalSince1970) - Int64(clamping: item.updatedAt))
                    TitleAndDetail(title: item.title, detail: "\(age) · \(shorten(item.cwd, controller.home))")
                }
                .buttonStyle(.plain)
                .disabled(!controller.connected)
            }
        } header: {
            HStack {
                Text("Claude 历史会话")
                Spacer()
                Button("刷新", action: controller.refreshHistory).font(.footnote).disabled(!controller.connected)
            }
        }
    }
}

private struct SessionRow: View {
    @ObservedObject var controller: HostController
    let session: SessionInfo
    let onClose: () -> Void

    var body: some View {
        HStack {
            Button { controller.openSession(session.id) } label: {
                HStack(spacing: 10) {
                    Circle().fill(session.running ? Color.running : .secondary).frame(width: 8, height: 8)
                    TitleAndDetail(title: session.title, detail: "\(kindName(session.kind)) · \(shorten(session.cwd, controller.home))")
                }
            }
            .buttonStyle(.plain)
            Button(action: onClose) {
                Image(systemName: "xmark").frame(width: 44, height: 44)
            }
            .buttonStyle(.borderless)
            .disabled(!controller.connected)
            .accessibilityLabel(session.running ? "结束并关闭会话" : "从列表中移除")
        }
    }
}

private struct TitleAndDetail: View {
    let title: String
    let detail: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
            Text(detail).font(.footnote).foregroundStyle(.secondary)
        }
        .lineLimit(1)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())
    }
}
