import Foundation

/// What is written in the input box of each session of a host, and what was
/// sent while the session could not be reached. Kept on disk, because iOS may
/// end the app at any time while it is in the background.
final class Drafts {
    /// Text at the start of a draft that was put back and not touched since.
    private struct Returned {
        var sent = ""
        var waiting = ""
        var text: String { join(sent, waiting) }
    }

    /// Cannot be typed, unlike a line break.
    private static let separator: Character = "\0"

    private let store: KeyValue
    private let hostId: String
    private var returned: [UInt64: Returned] = [:]

    init(_ store: KeyValue, hostId: String) {
        self.store = store
        self.hostId = hostId
    }

    func get(_ session: UInt64) -> String { store.get(draftKeys + "\(session)") ?? "" }

    func set(_ session: UInt64, _ text: String) {
        returned[session] = nil
        store.set(draftKeys + "\(session)", text.isEmpty ? nil : text)
    }

    /// Puts `text` in front of what is being written, behind text of the same
    /// kind that was put back before. What was already sent (`sent`) is older
    /// than what still waited.
    func putBack(_ session: UInt64, _ text: String, sent: Bool) {
        var now = returned[session] ?? Returned()
        var written = get(session)
        if !now.text.isEmpty, written.hasPrefix(now.text) {
            written.removeFirst(now.text.count)
            if written.hasPrefix("\n") { written.removeFirst() }
        }
        if sent { now.sent = join(now.sent, text) } else { now.waiting = join(now.waiting, text) }
        set(session, join(now.text, written))
        returned[session] = now
    }

    /// Remembers text that was not confirmed yet, in case the app is ended before it is.
    func addWaiting(_ session: UInt64, _ text: String) { setWaiting(session, waitingTexts(session) + [text]) }

    func waitingTexts(_ session: UInt64) -> [String] {
        store.get(waitingKeys + "\(session)")?.split(separator: Self.separator).map(String.init) ?? []
    }

    /// These texts arrived or were handed back.
    func removeWaiting(_ session: UInt64, _ texts: [String]) {
        var rest = waitingTexts(session)
        for text in texts {
            if let index = rest.firstIndex(of: text) { rest.remove(at: index) }
        }
        setWaiting(session, rest)
    }

    private func setWaiting(_ session: UInt64, _ texts: [String]) {
        store.set(waitingKeys + "\(session)", texts.isEmpty ? nil : texts.joined(separator: String(Self.separator)))
    }

    /// Returns text to the input boxes that still waited when the app was
    /// ended. Tells for which sessions.
    func recoverWaiting() -> Set<UInt64> {
        let sessions = self.sessions(waitingKeys)
        for session in sessions {
            waitingTexts(session).forEach { putBack(session, $0, sent: true) }
            setWaiting(session, [])
        }
        return sessions
    }

    /// Removes the drafts of sessions that no longer exist, and returns them.
    func keepOnly(_ existing: Set<UInt64>) -> [String] {
        sessions(draftKeys).subtracting(existing).sorted().map { session in
            defer { set(session, "") }
            return get(session)
        }
    }

    func removeAll() {
        store.keys.filter { $0.hasPrefix("\(hostId)/") }.forEach { store.set($0, nil) }
    }

    private var draftKeys: String { "\(hostId)/draft/" }
    private var waitingKeys: String { "\(hostId)/waiting/" }

    private func sessions(_ prefix: String) -> Set<UInt64> {
        Set(store.keys.filter { $0.hasPrefix(prefix) }.compactMap { UInt64($0.dropFirst(prefix.count)) })
    }
}

private func join(_ first: String, _ second: String) -> String {
    [first, second].filter { !$0.isEmpty }.joined(separator: "\n")
}
