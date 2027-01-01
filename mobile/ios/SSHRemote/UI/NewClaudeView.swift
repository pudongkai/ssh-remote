import SwiftUI

/// Choosing the project directory of a new Claude session.
struct NewClaudeView: View {
    @ObservedObject var controller: HostController
    @State private var path = ""

    var body: some View {
        NavigationStack {
            List {
                entry
                if let listed = controller.directories?.path { subdirectories(of: listed) } else { recent }
            }
            .navigationTitle("新建 Claude 会话")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消", action: controller.cancelChoosing) }
                ToolbarItem(placement: .confirmationAction) {
                    Button("开始") { controller.create(.claude, target) }
                        .disabled(!controller.connected || controller.creating || target.isEmpty)
                }
            }
        }
        // Browsing fills in the directory that is listed.
        .onChange(of: controller.directories?.path) { path = $0 ?? "" }
        .hostDialogs(controller)
    }

    private var target: String { path.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var entry: some View {
        Section("电脑上的项目目录") {
            TextField("~/work/项目", text: $path)
                .keyboardType(.URL)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.never)
                .accessibilityIdentifier("directory")
            Button("浏览子目录") { controller.browse(target.isEmpty ? "~" : target) }.disabled(!controller.connected)
            if let error = controller.choosingError { Banner(error, isError: true) }
            if !controller.connected { Banner("还没有连接到被控端") }
        }
    }

    private var recent: some View {
        Section("最近的项目") {
            if controller.directories?.recent.isEmpty == true { Text("没有最近的项目目录").foregroundStyle(.secondary) }
            ForEach(controller.directories?.recent ?? [], id: \.self) { directory in
                Button(shorten(directory, controller.home)) { path = directory }
            }
        }
    }

    private func subdirectories(of listed: String) -> some View {
        Section(shorten(listed, controller.home)) {
            Button("最近的项目") { controller.browse(nil) }
            if let parent = parentDirectory(listed) { Button("↑ 上一级") { controller.browse(parent) } }
            let entries = controller.directories?.entries ?? []
            if entries.isEmpty { Text("没有子目录").foregroundStyle(.secondary) }
            ForEach(entries, id: \.self) { name in Button(name) { controller.browse(joinPath(listed, name)) } }
        }
        .disabled(!controller.connected)
    }
}
