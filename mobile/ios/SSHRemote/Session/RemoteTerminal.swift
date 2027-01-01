import SwiftTerm
import UIKit

struct TermSize: Equatable {
    let cols: Int
    let rows: Int
}

/// Shows a program that runs on another computer: its output is handed to
/// `restore` and `append`, and what the terminal sends goes to `onSend`. The
/// remote side decides the size of the screen, which may differ from what
/// fits into the view.
final class RemoteTerminal: TerminalView, TerminalViewDelegate {
    /// As much as the host keeps (`SCROLLBACK_LINES` in crates/proto/src/term.rs).
    static let scrollbackLines = 5000

    /// Keys typed by the user, or, with `isAnswer`, an answer of the terminal to the program.
    var onSend: ((_ data: Data, _ isAnswer: Bool) -> Void)?
    /// The view has room for a screen of this size.
    var onViewSize: ((TermSize) -> Void)?
    /// The user wants larger (1) or smaller (-1) text.
    var onZoom: ((Int) -> Void)?

    private enum Feeding {
        case no, output
        /// The program already got its answers to what is being replayed.
        case replay
    }

    private var feeding = Feeding.no
    private var programScroll: UIPanGestureRecognizer!
    private var programScrolled: CGFloat = 0

    init(fontSize: Int) {
        let options = TerminalOptions(cursorStyle: .steadyBlock, scrollback: Self.scrollbackLines)
        super.init(frame: .zero, font: Self.font(fontSize), options: options)
        sizedByHost = true
        terminalDelegate = self
        onFittingSizeChanged = { [weak self] cols, rows in self?.onViewSize?(TermSize(cols: cols, rows: rows)) }
        inputAccessoryView = nil
        backgroundColor = .black
        nativeForegroundColor = UIColor(white: 0.9, alpha: 1)
        nativeBackgroundColor = .black
        keyboardAppearance = .dark
        contentInsetAdjustmentBehavior = .never
        scrollsToTop = false
        isDirectionalLockEnabled = true
        // Links are text here; a tap must not be swallowed by them.
        linkReporting = .none
        linkHighlightMode = .hoverWithModifier
        accessibilityIdentifier = "terminal"
        accessibilityLabel = "终端"
        programScroll = UIPanGestureRecognizer(target: self, action: #selector(scrollProgram(_:)))
        programScroll.maximumNumberOfTouches = 1
        addGestureRecognizer(programScroll)
        let menu = UIEditMenuInteraction(delegate: nil)
        addInteraction(menu)
        onMenu = { [weak menu] region in
            guard let region else { return menu?.dismissMenu() ?? () }
            menu?.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: CGPoint(x: region.midX, y: region.minY)))
        }
        addGestureRecognizer(UIPinchGestureRecognizer(target: self, action: #selector(zoom(_:))))
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not used") }

    private static func font(_ size: Int) -> UIFont { .monospacedSystemFont(ofSize: CGFloat(size), weight: .regular) }

    var fontSize: Int {
        get { Int(font.pointSize) }
        set { if newValue != fontSize { font = Self.font(newValue) } }
    }

    /// To be called when the terminal is no longer needed; its display timer keeps it alive until then.
    func close() { updateUiClosed() }

    var size: TermSize { TermSize(cols: getTerminal().cols, rows: getTerminal().rows) }
    var isBracketedPaste: Bool { getTerminal().bracketedPasteMode }

    /// Replaces everything with the state that `data` rebuilds on a screen of this size.
    func restore(_ data: Data, _ size: TermSize) {
        startOver(cols: size.cols, rows: size.rows)
        feed(data, as: .replay)
    }

    /// Handles new output of the program.
    func append(_ data: Data) { feed(data, as: .output) }

    private func feed(_ data: Data, as kind: Feeding) {
        feeding = kind
        defer { feeding = .no }
        feed(byteArray: [UInt8](data)[...])
    }

    /// Follows a change of the size of the remote screen.
    func resize(_ size: TermSize) { setHostSize(cols: size.cols, rows: size.rows) }

    func press(_ key: QuickKey) {
        scrollToCursor()
        send(txt: key.code(applicationCursor: getTerminal().applicationCursor))
    }

    override var accessibilityValue: String? {
        get { visibleText }
        set {}
    }

    // Gestures.

    override func gestureRecognizerShouldBegin(_ gesture: UIGestureRecognizer) -> Bool {
        guard mayBegin(gesture) else { return false }
        guard let pan = gesture as? UIPanGestureRecognizer, pan === programScroll || pan === panGestureRecognizer else {
            return super.gestureRecognizerShouldBegin(gesture)
        }
        let velocity = pan.velocity(in: self)
        let forProgram = programScrolls && abs(velocity.y) > abs(velocity.x)
        return (pan === programScroll) == forProgram
    }

    @objc private func scrollProgram(_ pan: UIPanGestureRecognizer) {
        if pan.state == .began { programScrolled = 0 }
        guard pan.state == .began || pan.state == .changed else { return }
        programScrolled += pan.translation(in: self).y
        pan.setTranslation(.zero, in: self)
        while abs(programScrolled) >= lineHeight {
            let up = programScrolled > 0
            programScrolled -= up ? lineHeight : -lineHeight
            scrollProgram(up: up, at: pan.location(in: self))
        }
    }

    /// Collects the movement of the fingers until it is worth a step.
    @objc private func zoom(_ pinch: UIPinchGestureRecognizer) {
        guard !(0.9...1.1).contains(pinch.scale) else { return }
        onZoom?(pinch.scale > 1 ? 1 : -1)
        pinch.scale = 1
    }

    /// Dragging scrolls instead of moving a pressed mouse, which a finger rarely means.
    override func mouseModeChanged(source: Terminal) {}

    /// Without characters that would end the paste early or do something else than typing.
    override func paste(_ sender: Any?) {
        guard let text = UIPasteboard.general.string else { return }
        let kept = text.unicodeScalars.filter { $0 != "\u{1b}" && !("\u{80}"..."\u{9f}").contains($0) }
        let typed = String(String.UnicodeScalarView(kept)).replacingOccurrences(of: "\r\n", with: "\r").replacingOccurrences(of: "\n", with: "\r")
        send(txt: isBracketedPaste ? "\u{1b}[200~\(typed)\u{1b}[201~" : typed)
    }

    // Reports of the terminal. Programs may not replace the clipboard of the
    // phone or read it, which is what the defaults of `clipboardCopy` and
    // `clipboardRead` do.

    func send(source: TerminalView, data: ArraySlice<UInt8>) {
        if feeding != .replay { onSend?(Data(data), feeding == .output) }
    }

    func bell(source: TerminalView) {
        if feeding != .replay { UIImpactFeedbackGenerator(style: .light).impactOccurred() }
    }

    func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {}
    func setTerminalTitle(source: TerminalView, title: String) {}
    func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
    func scrolled(source: TerminalView, position: Double) {}
    func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {}
    func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
}
