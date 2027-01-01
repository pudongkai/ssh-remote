import Foundation

/// An entry of the progress on screen. `id` stays the same while others are added and removed.
struct ProgressEntry: Identifiable, Equatable {
    let id: Int
    let item: ProgressItem
}

/// A Claude session that runs elsewhere on the host and is only looked at.
@MainActor
final class WatchedSession: ObservableObject {
    /// As last listed, also after the process has ended.
    @Published private(set) var info: ExternalInfo
    /// Whether the process is still in the list.
    @Published private(set) var listed = true
    /// `nil` until the host has answered.
    @Published private(set) var state: ProgressState?
    @Published private(set) var entries: [ProgressEntry] = []

    private var nextId = 0

    init(_ info: ExternalInfo) { self.info = info }

    var canBeContinued: Bool { listed && state != .ended && info.session.takeOverBlocked == nil }

    func onListed(_ list: [ExternalInfo]) {
        let now = list.first { $0.session.process == info.session.process }
        listed = now != nil
        if let now { info = now }
    }

    func onProgress(_ update: ProgressUpdate) {
        guard update.process == info.session.process else { return }
        state = update.state
        var new = update.cleared ? [] : entries
        new.removeFirst(min(Int(update.dropped), new.count))
        for item in update.added {
            new.append(ProgressEntry(id: nextId, item: item))
            nextId += 1
        }
        entries = new
    }
}

extension WatchedSession: Hashable {
    nonisolated static func == (a: WatchedSession, b: WatchedSession) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }
}
