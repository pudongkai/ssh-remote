import Foundation

extension SessionInfo {
    var size: TermSize { TermSize(cols: Int(cols), rows: Int(rows)) }
    var running: Bool { state == .running }
}

/// The session on screen: its terminal, and following it on the host. Follows
/// from the moment the size of the view is known. `subscribed` is the size of
/// a session that the host already follows for us because it just started it.
@MainActor
final class OpenSession: ObservableObject {
    private static let resizeDelay = 0.15

    let id: UInt64
    let terminal: RemoteTerminal

    /// The picture arrived over the current connection.
    @Published private(set) var live = false

    private let client: ClientProtocol
    private let mainThread: MainThread
    private let info: () -> SessionInfo?
    private let onSize: (TermSize) -> Void

    /// What fits into the view.
    private var viewSize: TermSize?
    /// The size last asked for; `nil` until the session is followed.
    private var requested: TermSize?
    /// The size the host was told when it began to follow for us; the first picture has it.
    private var attached: TermSize?
    private var cancelResize: (() -> Void)?
    private var closed = false

    init(
        id: UInt64, subscribed: TermSize?, fontSize: Int, client: ClientProtocol, mainThread: MainThread,
        info: @escaping () -> SessionInfo?, onSize: @escaping (TermSize) -> Void
    ) {
        self.id = id
        self.client = client
        self.mainThread = mainThread
        self.info = info
        self.onSize = onSize
        requested = subscribed
        attached = subscribed
        terminal = RemoteTerminal(fontSize: fontSize)
        terminal.onSend = { [weak self] in self?.send($0, isAnswer: $1) }
        terminal.onViewSize = { [weak self] in self?.onViewSize($0) }
    }

    /// Input makes the host give the session our size. Answers to the program
    /// must not do that while another device is using it; that one answers.
    private func send(_ data: Data, isAnswer: Bool) {
        if closed || (isAnswer && info()?.size != viewSize) { return }
        _ = client.input(id: id, data: data)
    }

    /// The keyboard sliding in changes the size many times in a row; only the
    /// last one is worth redrawing the remote program for.
    func onViewSize(_ size: TermSize) {
        if closed { return }
        let first = viewSize == nil
        viewSize = size
        cancelResize?()
        if first { applySize() } else { cancelResize = mainThread.postDelayed(Self.resizeDelay) { [weak self] in self?.applySize() } }
    }

    /// The host does not follow the session for us any more; `follow` asks for it once it was started again.
    func onLost() {
        requested = nil
        attached = nil
        live = false
    }

    /// A finished session was started again. If we attached over this
    /// connection and got no picture, the host had none and refused.
    func onRestarted() {
        if attached != nil && !live { onLost() }
    }

    /// Follows the session unless that was already asked for.
    func follow() {
        if requested == nil { applySize() }
    }

    /// Follows the session, or gives it the size of this device.
    func applySize() {
        guard let size = viewSize else { return }
        onSize(size)
        let session = info()
        if requested == nil {
            if session?.state == .lost { return }
            _ = client.attach(id: id, cols: UInt16(size.cols), rows: UInt16(size.rows))
            attached = size
        } else if size != requested && session?.running == true {
            _ = client.resize(id: id, cols: UInt16(size.cols), rows: UInt16(size.rows))
        } else {
            return
        }
        requested = size
    }

    /// The user looks at this device again after another one may have changed the size.
    func reclaimSize() {
        guard let size = viewSize, let session = info(), live, session.running, session.size != size else { return }
        requested = size
        _ = client.resize(id: id, cols: UInt16(size.cols), rows: UInt16(size.rows))
    }

    func onDisconnected() {
        live = false
        attached = nil
    }

    /// The list of sessions arrived; on a new connection the library now follows with the latest size.
    func onListed() { attached = attached ?? requested }

    /// The first picture of a running session has the size we attached with.
    /// Later ones replace output that was skipped and have the size of the
    /// session, which another device may have changed, like those of finished
    /// sessions.
    func onSnapshot(_ data: Data) {
        let session = info()
        let own = live || session?.running == false ? session?.size : nil
        guard let size = own ?? attached ?? session?.size else { return }
        terminal.restore(data, size)
        live = true
    }

    func onOutput(_ data: Data) { terminal.append(data) }

    /// Another device, or the host answering us, changed the size.
    func onRemoteSize(_ size: TermSize) {
        if live { terminal.resize(size) }
    }

    func close() {
        closed = true
        cancelResize?()
        terminal.close()
    }
}

extension OpenSession: Hashable {
    nonisolated static func == (a: OpenSession, b: OpenSession) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }
}
