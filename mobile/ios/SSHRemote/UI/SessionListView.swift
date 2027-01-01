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
            Button("恢复") { controller.resume(item) }
            Button("取消", role: .cancel) {}
        } message: { item in
            Text("\(item.title.prefix(100))\n\n恢复后接着原来的对话。正在别的终端里运行的会话列在“其他位置运行中”，请到那里继续；没有列出、但你知道它还在运行的，请先在那边关掉，否则两边会同时写同一份记录。")
        }
    }

    @ViewBuilder private var sessions: some View {
        let running = controller.sessions.reversed().filter(\.running)
        let finished = controller.sessions.reversed().filter { !$0.running }
        Section("运行中") {
            if running.isEmpty { Text("还没有会话").foregroundStyle(.secondary) }
            ForEach(running, id: \.id, content: row)
        }
        if !controller.external.isEmpty {
            Section("其他位置运行中") {
                ForEach(controller.external, id: \.session.process) { info in
                    Button { controller.watch(info) } label: { ExternalRow(info: info, home: controller.home) }.buttonStyle(.plain)
                }
            }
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
                    if let active = controller.sessionOf(item) { controller.openSession(active) } else { resuming = item }
                } label: {
                    HStack(spacing: 10) {
                        let running = controller.sessionOf(item) != nil
                        if running { Circle().fill(Color.running).frame(width: 8, height: 8) }
                        let now = Int64(Date.now.timeIntervalSince1970)
                        TitleAndDetail(title: item.title, detail: historyDetail(item, now: now, running: running, controller.home))
                    }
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

private struct ExternalRow: View {
    let info: ExternalInfo
    let home: String

    var body: some View {
        HStack(spacing: 10) {
            Circle().fill(Color.running).frame(width: 8, height: 8)
            VStack(alignment: .leading, spacing: 2) {
                TitleAndDetail(title: info.session.title, detail: externalDetail(info, home))
                if let shared = info.shared { Text(shared).font(.footnote).foregroundStyle(.red) }
            }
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
