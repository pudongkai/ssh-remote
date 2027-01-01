import Foundation
@testable import SSHRemote
import SwiftTerm

final class MemoryKeyValue: KeyValue {
    private var values: [String: String] = [:]
    func get(_ key: String) -> String? { values[key] }
    func set(_ key: String, _ value: String?) { values[key] = value }
    var keys: [String] { Array(values.keys) }
}

/// Runs everything at once, except what is delayed: `elapse` runs that.
final class DirectThread: MainThread, @unchecked Sendable {
    private var delayed: [(id: UUID, action: @MainActor () -> Void)] = []

    func run(_ action: @escaping @MainActor () -> Void) {
        if Thread.isMainThread { MainActor.assumeIsolated(action) } else { AppMainThread().run(action) }
    }

    func post(_ action: @escaping @MainActor () -> Void) { run(action) }

    func postDelayed(_ seconds: Double, _ action: @escaping @MainActor () -> Void) -> () -> Void {
        let id = UUID()
        delayed.append((id, action))
        return { self.delayed.removeAll { $0.id == id } }
    }

    func elapse() {
        let due = delayed
        delayed = []
        due.forEach { run($0.action) }
    }
}

/// Notes the requests, in the order they were made.
final class FakeClient: ClientProtocol, @unchecked Sendable {
    var calls: [String] = []
    var online = true
    var submitAccepted = true
    var detached: [String] = []
    var unconfirmed: [UnsentText] = []

    func takeCalls() -> [String] {
        defer { calls = [] }
        return calls
    }

    private func note(_ call: String) -> Bool {
        calls.append(call)
        return online
    }

    func attach(id: UInt64, cols: UInt16, rows: UInt16) -> Bool { note("attach \(id) \(cols)x\(rows)") }
    func closeSession(id: UInt64) -> Bool { note("close \(id)") }
    func closeProgress() -> Bool { note("stop watching") }
    func connect() { _ = note("connect") }
    func create(kind: SessionKind, cwd: String, resume: String?, cols: UInt16, rows: UInt16) -> Bool {
        note("create \(kind) \(cwd) \(resume ?? "-") \(cols)x\(rows)")
    }
    func detach(id: UInt64) -> [String] {
        _ = note("detach \(id)")
        return detached
    }
    func disconnect() -> [UnsentText] {
        _ = note("disconnect")
        return unconfirmed
    }
    func input(id: UInt64, data: Data) -> Bool {
        note("input \(id) \(String(decoding: data, as: UTF8.self).replacingOccurrences(of: "\u{1b}", with: "^"))")
    }
    func listDirs(path: String?) -> Bool { note("dirs \(path ?? "-")") }
    func listHistory() -> Bool { note("history") }
    func networkChanged() { _ = note("network") }
    func openProgress(process: ExternalProcess) -> Bool { note("watch \(process.pid)") }
    func resize(id: UInt64, cols: UInt16, rows: UInt16) -> Bool { note("resize \(id) \(cols)x\(rows)") }
    func restart(id: UInt64) -> Bool { note("restart \(id)") }
    func submit(id: UInt64, text: String, bracketed: Bool) -> Bool {
        _ = note("submit \(id) \(text) \(bracketed)")
        return submitAccepted
    }
    func takeOver(claudeSessionId: String, process: ExternalProcess, cols: UInt16, rows: UInt16) -> Bool {
        note("take over \(claudeSessionId) \(process.pid) \(cols)x\(rows)")
    }
}

func externalInfo(_ claudeSessionId: String, pid: UInt32, blocked: String? = nil) -> ExternalInfo {
    let session = ExternalSession(
        process: ExternalProcess(pid: pid, startedAt: 1), claudeSessionId: claudeSessionId, title: "demo", cwd: "/Users/me/demo",
        app: "cli", status: .idle, activeSession: nil, takeOverBlocked: blocked)
    return ExternalInfo(session: session, source: "终端", status: "空闲", shared: nil, takeOverPrompt: "结束吗？")
}

func sessionInfo(
    _ id: UInt64, _ state: SessionState = .running, _ cols: UInt16 = 40, _ rows: UInt16 = 20, kind: SessionKind = .shell,
    claudeSessionId: String? = nil
) -> SessionInfo {
    SessionInfo(
        id: id, kind: kind, cwd: "/Users/me/demo", claudeSessionId: claudeSessionId, title: "demo", createdAt: 0, lastActiveAt: 0,
        state: state, cols: cols, rows: rows)
}

extension RemoteTerminal {
    /// Everything in the terminal.
    var allText: String {
        getTerminal().getText(start: Position(col: 0, row: 0), end: Position(col: size.cols, row: Int.max)).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
