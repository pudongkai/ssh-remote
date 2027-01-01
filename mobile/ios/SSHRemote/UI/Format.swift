func kindName(_ kind: SessionKind) -> String { kind == .claude ? "Claude" : "终端" }

/// Where a session elsewhere runs and what it is doing.
func externalDetail(_ info: ExternalInfo, _ home: String) -> String {
    [info.source, info.status, shorten(info.session.cwd, home)].compactMap { $0 }.joined(separator: " · ")
}

/// When a past session was last used, and whether it runs on sshr now.
func historyDetail(_ item: HistoryItem, now: Int64, running: Bool, _ home: String) -> String {
    [running ? "运行中" : nil, age(now - Int64(clamping: item.updatedAt)), shorten(item.cwd, home)].compactMap { $0 }.joined(separator: " · ")
}

/// `path` with the home directory as `~`.
func shorten(_ path: String, _ home: String) -> String {
    guard !home.isEmpty, path == home || path.hasPrefix(home + "/") else { return path }
    return "~" + path.dropFirst(home.count)
}

func age(_ seconds: Int64) -> String {
    switch seconds {
    case ..<60: return "刚刚"
    case ..<3600: return "\(seconds / 60) 分钟前"
    case ..<86_400: return "\(seconds / 3600) 小时前"
    default: return "\(seconds / 86_400) 天前"
    }
}

/// The directory above `path`; `nil` for the root.
func parentDirectory(_ path: String) -> String? {
    let names = path.split(separator: "/")
    return names.isEmpty ? nil : "/" + names.dropLast().joined(separator: "/")
}

func joinPath(_ directory: String, _ name: String) -> String {
    directory.hasSuffix("/") ? directory + name : "\(directory)/\(name)"
}
