import Foundation

/// Answer to `HostController.browse`: the subdirectories of `path`, or only the recent directories.
struct Directories: Equatable {
    let recent: [String]
    let path: String?
    let entries: [String]
}

/// Connection to one host and what its screens show.
@MainActor
final class HostController: ObservableObject {
    /// Until a terminal was on screen: what a phone held upright has room for.
    static let defaultSize = TermSize(cols: 48, rows: 30)
    /// Longer than the library takes to notice a dead connection (`IDLE_TIMEOUT` in crates/proto).
    private static let confirmDelay = 20.0
    private static let releaseDelay = 2.0
    private static let notConnected = "还没有连接到被控端，请稍后再试。"

    let host: Host
    private let drafts: Drafts
    private let mainThread: MainThread
    private let onTrusted: (String) -> Void
    private let fontSize: () -> Int
    private var client: ClientProtocol!

    @Published private(set) var connection = ConnectionState.connecting
    @Published private(set) var home = ""
    @Published private(set) var sessions: [SessionInfo] = []
    @Published private(set) var history: [HistoryItem] = []
    /// Claude sessions that run elsewhere on the host.
    @Published private(set) var external: [ExternalInfo] = []
    /// Fingerprint of a host seen for the first time, which the user is asked about.
    @Published private(set) var unknownHostKey: String?

    /// The directories to choose from while a Claude session is being created.
    @Published private(set) var choosing = false
    @Published private(set) var directories: Directories?
    @Published private(set) var choosingError: String?

    /// The session on screen.
    @Published private(set) var open: OpenSession?
    /// The session elsewhere whose progress is on screen. Never together with `open`.
    @Published private(set) var watched: WatchedSession?
    /// The Claude session whose process elsewhere is being ended to continue it
    /// here. Survives a lost connection: the library tells later how it went.
    @Published private(set) var continuing: String?
    /// The input box of the session on screen.
    @Published private(set) var draft = ""
    /// Last problem the host reported.
    @Published private(set) var error: String?
    /// Something that worked, but is not on screen.
    @Published private(set) var news: String?
    /// Why text is back in the input box.
    @Published private(set) var notice: String?
    /// Text whose session is gone, so that there is no input box to return it to.
    @Published private(set) var homeless: String?
    /// A session was asked for and has not been opened yet.
    @Published private(set) var creating = false

    /// A session to open once the list arrived, if it still exists.
    private var openFirst: UInt64?
    private var answerHostKey: ((Bool) -> Void)?
    private var closed = false
    /// The current connection reported its sessions.
    private var listed = false
    private var size = HostController.defaultSize
    private var recovered: Set<UInt64>
    private var cancelConfirm: (() -> Void)?
    /// Sessions that were just left and may have text that is not confirmed.
    private var leaving: Set<UInt64> = []

    init(
        host: Host, drafts: Drafts, mainThread: MainThread, openFirst: UInt64? = nil, fontSize: @escaping () -> Int,
        onTrusted: @escaping (String) -> Void, makeClient: (Listener) throws -> ClientProtocol
    ) rethrows {
        self.host = host
        self.drafts = drafts
        self.mainThread = mainThread
        self.openFirst = openFirst
        self.fontSize = fontSize
        self.onTrusted = onTrusted
        recovered = drafts.recoverWaiting()
        client = try makeClient(Reports(self, mainThread))
    }

    var connected: Bool {
        if case .connected = connection { return true }
        return false
    }

    func session(_ id: UInt64) -> SessionInfo? { sessions.first { $0.id == id } }

    /// The running session that holds this past conversation. The list of
    /// sessions is newer than the history.
    func sessionOf(_ item: HistoryItem) -> UInt64? {
        item.activeSession.flatMap { session($0)?.running == true ? $0 : nil }
    }

    func connect() {
        connection = .connecting
        client.connect()
    }

    func networkChanged() { client.networkChanged() }

    /// The app is in the foreground again.
    func onForeground() {
        client.networkChanged()
        open?.reclaimSize()
    }

    /// Ends the connection; the sessions keep running on the host.
    func close() {
        let old = open?.id
        closeSession()
        watched = nil
        closed = true
        let unconfirmed = client.disconnect()
        unconfirmed.forEach { drafts.putBack($0.id, $0.text, sent: true) }
        // Everything else arrived.
        for id in leaving.union(unconfirmed.map(\.id)).union(old.map { [$0] } ?? []) {
            drafts.removeWaiting(id, drafts.waitingTexts(id))
        }
        trustHost(false)
        // The library may be handing back text at this moment.
        _ = mainThread.postDelayed(Self.releaseDelay) { [self] in withExtendedLifetime(self) {} }
    }

    // MARK: Requests of the user

    func openSession(_ id: UInt64) { show(id, subscribed: nil) }

    func closeSession() {
        guard let old = leaveSession() else { return }
        let returned = client.detach(id: old.id)
        returned.forEach { drafts.putBack(old.id, $0, sent: false) }
        drafts.removeWaiting(old.id, returned)
    }

    private func leaveSession() -> OpenSession? {
        guard let old = open else { return nil }
        cancelConfirm?()
        open = nil
        old.close()
        notice = nil
        // The library still hands back what was sent and is not confirmed.
        leaving.insert(old.id)
        _ = mainThread.postDelayed(Self.confirmDelay) { [weak self] in
            guard let self else { return }
            leaving.remove(old.id)
            if !closed && open?.id != old.id { drafts.removeWaiting(old.id, drafts.waitingTexts(old.id)) }
        }
        return old
    }

    func create(_ kind: SessionKind, _ directory: String, resume: String? = nil) {
        choosingError = nil
        start { client.create(kind: kind, cwd: directory, resume: resume, cols: UInt16(size.cols), rows: UInt16(size.rows)) }
    }

    /// Continues a past session, or shows it if it is running elsewhere by now.
    func resume(_ item: HistoryItem) {
        if watchIfElsewhere(item.claudeSessionId) { return }
        stopContinuing(item.claudeSessionId)
        create(.claude, item.cwd, resume: item.claudeSessionId)
    }

    func restart(_ id: UInt64) {
        let claudeSessionId = session(id)?.claudeSessionId
        if watchIfElsewhere(claudeSessionId) { return }
        stopContinuing(claudeSessionId)
        start { client.restart(id: id) }
    }

    /// The user starts the session again instead of waiting for it to be continued.
    private func stopContinuing(_ claudeSessionId: String?) {
        if connected && continuing == claudeSessionId { continuing = nil }
    }

    private func watchIfElsewhere(_ claudeSessionId: String?) -> Bool {
        guard let elsewhere = external.first(where: { $0.session.claudeSessionId == claudeSessionId }) else { return false }
        watch(elsewhere)
        return true
    }

    /// Shows the progress of a session elsewhere.
    func watch(_ info: ExternalInfo) {
        closeSession()
        error = nil
        watched = WatchedSession(info)
        // Without a connection the library asks as soon as there is one.
        _ = client.openProgress(process: info.session.process)
    }

    func stopWatching() {
        if watched == nil { return }
        watched = nil
        _ = client.closeProgress()
    }

    /// Ends the process on screen, to which the user agreed, and continues its session here.
    func takeOver() {
        guard let session = watched?.info.session, continuing == nil, !creating else { return }
        request {
            client.takeOver(
                claudeSessionId: session.claudeSessionId, process: session.process, cols: UInt16(size.cols), rows: UInt16(size.rows))
        }
        if error == nil { continuing = session.claudeSessionId }
    }

    /// Pressing the button twice must not start two sessions.
    private func start(_ send: () -> Bool) {
        if creating { return }
        request(send)
        creating = error == nil
    }

    func endSession(_ id: UInt64) { request { client.closeSession(id: id) } }

    func refreshHistory() { request(client.listHistory) }

    func chooseDirectory() {
        choosing = true
        choosingError = nil
        directories = nil
        _ = client.listDirs(path: nil)
    }

    /// `nil` goes back to the recent directories.
    func browse(_ path: String?) { choosingError = client.listDirs(path: path) ? nil : Self.notConnected }

    func cancelChoosing() { choosing = false }

    private func request(_ send: () -> Bool) { error = send() ? nil : Self.notConnected }

    func write(_ text: String) {
        draft = text
        if let open { drafts.set(open.id, text) }
    }

    /// Sends the text in the input box; without a connection, as soon as there is one.
    func submit() {
        guard let session = open else { return }
        let text = draft.trimmingEnd()
        if text.isEmpty { return }
        // Claude always takes pasted text as one piece; before its picture arrived the terminal does not know yet.
        let claude = self.session(session.id)?.kind == .claude
        let bracketed = session.terminal.isBracketedPaste || (claude && !session.live)
        drafts.addWaiting(session.id, text)
        if client.submit(id: session.id, text: text, bracketed: bracketed) {
            write("")
            notice = session.live ? nil : "已保存，恢复连接后自动发送。"
            session.terminal.scrollToCursor()
            if session.live { confirmSoon(session.id) }
        } else {
            drafts.removeWaiting(session.id, [text])
            notice = "会话已结束，恢复后再发送。"
        }
    }

    /// The library hands text back that did not arrive. If it has not done so
    /// after a while without losing the connection, the text arrived.
    private func confirmSoon(_ id: UInt64) {
        cancelConfirm?()
        let sent = drafts.waitingTexts(id)
        cancelConfirm = mainThread.postDelayed(Self.confirmDelay) { [weak self] in self?.drafts.removeWaiting(id, sent) }
    }

    func press(_ key: QuickKey) { open?.terminal.press(key) }

    func dismissError() { error = nil }
    func dismissNews() { news = nil }
    func dismissNotice() { notice = nil }
    func dismissHomeless() { homeless = nil }

    /// The answer of the user to `unknownHostKey`.
    func trustHost(_ trust: Bool) {
        if trust, let unknownHostKey { onTrusted(unknownHostKey) }
        unknownHostKey = nil
        answerHostKey?(trust)
        answerHostKey = nil
    }

    private func show(_ id: UInt64, subscribed: TermSize?) {
        stopWatching()
        if open?.id != id { closeSession() } else { open?.close() }
        error = nil
        news = nil
        draft = drafts.get(id)
        if recovered.remove(id) != nil && !draft.isEmpty {
            notice = "上次的内容可能没有送到，已放回输入框。请对照画面确认，再决定要不要重发。"
        }
        open = OpenSession(
            id: id, subscribed: subscribed, fontSize: fontSize(), client: client, mainThread: mainThread,
            info: { [weak self] in self?.session(id) }, onSize: { [weak self] in self?.size = $0 })
    }

    // MARK: Reports of the library

    fileprivate func report(_ action: () -> Void) {
        if !closed { action() }
    }

    func onState(_ state: ConnectionState) {
        connection = state
        listed = false
        creating = false
        cancelConfirm?()
        open?.onDisconnected()
        guard case .connected(_, let homeDir, _) = state else { return }
        home = homeDir
        error = nil
        _ = client.listHistory()
        // An answer lost with the old connection is asked for again.
        if choosing && directories == nil { _ = client.listDirs(path: nil) }
    }

    func onSessions(_ new: [SessionInfo]) {
        let before = Dictionary(sessions.map { ($0.id, $0) }) { $1 }
        sessions = new
        let ended = new.contains { !$0.running && before[$0.id]?.running == true }
        // The history marks the conversations that are running.
        let started = listed && new.contains { $0.running && $0.kind == .claude && before[$0.id]?.running != true }
        listed = true
        if ended || started { _ = client.listHistory() }
        if let open { followOpen(open, before[open.id]) }
        drafts.keepOnly(Set(new.map(\.id))).forEach(keepHomeless)
        if let id = openFirst, session(id) != nil, open == nil { openSession(id) }
        openFirst = nil
    }

    private func followOpen(_ open: OpenSession, _ before: SessionInfo?) {
        guard let now = session(open.id) else {
            // Nothing to detach from; waiting text comes back through `onUnsent`.
            _ = leaveSession()
            error = error ?? "会话已关闭"
            return
        }
        // Before `onListed`: a new connection attaches only with this list, so nothing was refused yet.
        if before?.running == false && now.running { open.onRestarted() }
        open.onListed()
        if now.state == .lost { open.onLost() }
        // The answer to our own restart follows the session, too.
        if !creating { open.follow() }
        if let before, now.size != before.size { open.onRemoteSize(now.size) }
    }

    func onHistory(_ items: [HistoryItem]) {
        var seen: Set<String> = []
        history = items.filter { seen.insert($0.claudeSessionId).inserted }
    }

    func onExternal(_ new: [ExternalInfo]) {
        let ended = external.contains { old in !new.contains { $0.session.process == old.session.process } }
        external = new
        watched?.onListed(new)
        // What ended belongs to the past sessions now.
        if ended { _ = client.listHistory() }
    }

    func onProgress(_ update: ProgressUpdate) { watched?.onProgress(update) }

    func onTakeOverFailed(_ claudeSessionId: String, _ message: String) {
        if continuing == claudeSessionId { continuing = nil }
        error = message
    }

    func onDirs(_ new: Directories) {
        directories = new
        choosingError = nil
    }

    func onOpened(_ session: SessionInfo) {
        let continued = continuing != nil && continuing == session.claudeSessionId
        if continued { continuing = nil }
        if continued && !stillWaitsFor(session) {
            _ = client.detach(id: session.id)
            news = "“\(session.title)”已经在 sshr 里继续，可以从会话列表里打开。"
            return
        }
        choosing = false
        creating = false
        show(session.id, subscribed: session.size)
    }

    /// Whether the user has not gone to something else since continuing this
    /// session. What is typed there must not end up in this one.
    private func stillWaitsFor(_ session: SessionInfo) -> Bool {
        if choosing || creating { return false }
        if let open { return open.id == session.id }
        guard let watched else { return true }
        return watched.info.session.claudeSessionId == session.claudeSessionId
    }

    func onSnapshot(_ id: UInt64, _ data: Data) {
        guard let session = open, session.id == id else { return }
        session.onSnapshot(data)
        // The library sends the waiting text right after this.
        confirmSoon(id)
        if notice != nil && draft.isEmpty { notice = nil }
    }

    func onOutput(_ id: UInt64, _ data: Data) {
        if open?.id == id { open?.onOutput(data) }
    }

    /// Also counts while the screens are being left.
    func onUnsent(_ id: UInt64, _ text: String, maybeSent: Bool) {
        drafts.removeWaiting(id, [text])
        if session(id) == nil && !closed { return keepHomeless(text) }
        drafts.putBack(id, text, sent: maybeSent)
        guard open?.id == id else { return }
        draft = drafts.get(id)
        notice = maybeSent
            ? "连接断开时，这段内容可能没有送到，已放回输入框。请等画面恢复后确认，再决定要不要重发。"
            : "会话已结束，没有发出的内容放回了输入框。"
    }

    private func keepHomeless(_ text: String) {
        homeless = [homeless, text].compactMap { $0 }.joined(separator: "\n")
    }

    func onError(_ code: ErrorCode, _ message: String) {
        creating = false
        if choosing && code != .claudeNotFound { choosingError = message } else { error = message }
        // Another device may have restarted the session before us.
        open?.follow()
    }

    fileprivate func onHostKey(_ fingerprint: String, answer: @escaping (Bool) -> Void) {
        if closed { return answer(false) }
        unknownHostKey = fingerprint
        answerHostKey = answer
    }
}

/// Passes the calls of the library on to the controller, without keeping it
/// alive: the library holds on to its listener.
///
/// The calls wait until they are handled. Without that, output would pile up
/// in memory while the phone is busy; so the host notices and skips ahead.
private final class Reports: Listener, @unchecked Sendable {
    private weak var controller: HostController?
    private let mainThread: MainThread

    init(_ controller: HostController, _ mainThread: MainThread) {
        self.controller = controller
        self.mainThread = mainThread
    }

    private func report(_ action: @escaping @MainActor (HostController) -> Void) {
        mainThread.run { [weak self] in
            guard let controller = self?.controller else { return }
            controller.report { action(controller) }
        }
    }

    func onState(state: ConnectionState) { report { $0.onState(state) } }
    func onSessions(sessions: [SessionInfo]) { report { $0.onSessions(sessions) } }
    func onHistory(items: [HistoryItem]) { report { $0.onHistory(items) } }
    func onExternal(sessions: [ExternalInfo]) { report { $0.onExternal(sessions) } }
    func onProgress(update: ProgressUpdate) { report { $0.onProgress(update) } }
    func onTakeOverFailed(claudeSessionId: String, message: String) { report { $0.onTakeOverFailed(claudeSessionId, message) } }
    func onDirs(recent: [String], path: String?, entries: [String]) {
        report { $0.onDirs(Directories(recent: recent, path: path, entries: entries)) }
    }
    func onOpened(session: SessionInfo) { report { $0.onOpened(session) } }
    func onSnapshot(id: UInt64, data: Data) { report { $0.onSnapshot(id, data) } }
    func onOutput(id: UInt64, data: Data) { report { $0.onOutput(id, data) } }
    func onError(code: ErrorCode, message: String) { report { $0.onError(code, message) } }

    func onUnsent(id: UInt64, text: String, maybeSent: Bool) {
        mainThread.run { [weak self] in self?.controller?.onUnsent(id, text, maybeSent: maybeSent) }
    }

    func onHostKey(fingerprint: String) -> Bool {
        let answered = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var trusted = false
        mainThread.post { [weak self] in
            guard let controller = self?.controller else {
                answered.signal()
                return
            }
            controller.onHostKey(fingerprint) {
                trusted = $0
                answered.signal()
            }
        }
        answered.wait()
        return trusted
    }
}

extension String {
    func trimmingEnd() -> String {
        guard let last = lastIndex(where: { !$0.isWhitespace }) else { return "" }
        return String(self[...last])
    }
}
