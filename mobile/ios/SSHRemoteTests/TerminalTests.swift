import XCTest
@testable import SSHRemote
@testable import SwiftTerm

/// A view that tells what a finger would make it tell.
private final class TouchedTerminal: TerminalView {
    var touched = false
    var coasting = false
    override var isTracking: Bool { touched }
    override var isDecelerating: Bool { coasting }
}

@MainActor
final class TerminalTests: XCTestCase {
    private var sent: [String] = []
    private var sizes: [TermSize] = []

    /// A terminal of this size in a view that has room for `visible` columns and rows.
    private func terminal(_ cols: Int, _ rows: Int, visible: TermSize? = nil, _ text: String = "") -> RemoteTerminal {
        let terminal = RemoteTerminal(fontSize: 12)
        terminal.onSend = { data, _ in self.sent.append(String(decoding: data, as: UTF8.self)) }
        terminal.onViewSize = { self.sizes.append($0) }
        let visible = visible ?? TermSize(cols: cols, rows: rows)
        terminal.frame = CGRect(
            x: 0, y: 0, width: (CGFloat(visible.cols) + 0.5) * terminal.cellDimension.width,
            height: (CGFloat(visible.rows) + 0.5) * terminal.cellDimension.height)
        terminal.layoutIfNeeded()
        terminal.restore("\u{1b}c\u{1b}[3J\(text)".bytes, TermSize(cols: cols, rows: rows))
        return terminal
    }

    private func lines(_ range: ClosedRange<Int>) -> String { range.map { "line \($0)" }.joined(separator: "\r\n") }

    private func scrollUp(_ terminal: RemoteTerminal, rows: Int) {
        terminal.getTerminal().setViewYDisp(terminal.getTerminal().displayBuffer.yBase - rows)
        terminal.setManualScrolling(true)
        terminal.updateScroller()
    }

    private func row(_ terminal: RemoteTerminal) -> Int { Int((terminal.contentOffset.y / terminal.lineHeight).rounded()) }

    /// Output of Claude Code recorded for the tests of the host.
    private func recorded(_ name: String) throws -> Data {
        let repository = URL(fileURLWithPath: #filePath).appending(path: "../../../..").standardized
        return try Data(contentsOf: repository.appending(path: "crates/host/src/term/testdata/\(name).bin"))
    }

    // MARK: Reading

    func testARestoredScreenReplacesEverything() {
        let terminal = terminal(20, 5)
        terminal.restore("\u{1b}[?1049h\u{1b}[?2004h\u{1b}[31mold\u{1b}[".bytes, TermSize(cols: 20, rows: 5))
        terminal.restore("\u{1b}c\u{1b}[3Jnew".bytes, TermSize(cols: 30, rows: 6))
        XCTAssertEqual(terminal.allText, "new")
        XCTAssertFalse(terminal.getTerminal().isDisplayBufferAlternate)
        XCTAssertFalse(terminal.isBracketedPaste)
        XCTAssertEqual(terminal.size, TermSize(cols: 30, rows: 6))
    }

    func testACharacterCutInTwoIsCompletedByTheOutputAfterTheSnapshot() {
        let terminal = terminal(20, 5)
        let bytes = "中文".bytes
        terminal.restore("\u{1b}c\u{1b}[3J".bytes + bytes.prefix(4), TermSize(cols: 20, rows: 5))
        terminal.append(bytes.dropFirst(4))
        XCTAssertEqual(terminal.allText, "中文")
        XCTAssertEqual(terminal.accessibilityValue?.trimmingCharacters(in: .newlines), "中文")
    }

    func testModesTheHostRestoresAreNotShownAsText() {
        let terminal = terminal(40, 5, "\u{1b}[?2004h\u{1b}[?1004h\u{1b}[>4;2m\u{1b}[>1u\u{1b}[<u\u{1b}[?2026h\u{1b}[?2026l\u{1b}[=1;1ux")
        XCTAssertEqual(terminal.allText, "x")
        XCTAssertTrue(terminal.isBracketedPaste)
    }

    func testRecordedOutputOfClaudeCodeIsUnderstood() throws {
        for (name, expected) in ["startup": "Claude Code", "permission": "1. Yes", "reply": "❯", "long_output": "❯"] {
            let terminal = terminal(80, 24)
            terminal.restore(try recorded(name), TermSize(cols: 80, rows: 24))
            let text = terminal.allText
            XCTAssertTrue(text.contains(expected), "\(name):\n\(text)")
            XCTAssertNil(text.range(of: #"\[[<>=?]?\d*[;\d]*[a-zA-Z]"#, options: .regularExpression), "\(name):\n\(text)")
        }
    }

    func testProgramsCannotUseTheClipboard() {
        UIPasteboard.general.string = "mine"
        let terminal = terminal(20, 5)
        terminal.append("\u{1b}]52;c;\(Data("theirs".utf8).base64EncodedString())\u{7}\u{1b}]52;c;?\u{7}".bytes)
        XCTAssertEqual(UIPasteboard.general.string, "mine")
        XCTAssertEqual(sent, [])
    }

    // MARK: Size

    func testTheViewTellsItsSizeAndTheHostDecides() {
        let terminal = terminal(100, 40, visible: TermSize(cols: 30, rows: 10), "\u{1b}[?2004h")
        XCTAssertEqual(sizes, [TermSize(cols: 30, rows: 10)])
        XCTAssertEqual(terminal.size, TermSize(cols: 100, rows: 40))
        terminal.fontSize = 24
        terminal.layoutIfNeeded()
        XCTAssertEqual(terminal.size, TermSize(cols: 100, rows: 40))
        XCTAssertLessThan(sizes.last!.cols, 20)
        XCTAssertTrue(terminal.isBracketedPaste)
        terminal.resize(TermSize(cols: 50, rows: 12))
        XCTAssertEqual(terminal.size, TermSize(cols: 50, rows: 12))
        XCTAssertTrue(terminal.isBracketedPaste)
    }

    // MARK: Scrolling

    func testFollowsTheCursorOfAScreenHigherThanTheView() {
        let terminal = terminal(20, 30, visible: TermSize(cols: 20, rows: 10), "top")
        XCTAssertEqual(row(terminal), 0)
        terminal.append("\u{1b}[25;1Hprompt".bytes)
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertTrue(terminal.visibleText.hasSuffix("prompt"), terminal.visibleText)
        terminal.append("\u{1b}[H".bytes)
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertEqual(row(terminal), 0)
    }

    func testStaysOnTheSameLinesWhenScrolledUp() {
        let terminal = terminal(20, 10, lines(1...50))
        XCTAssertTrue(terminal.visibleText.hasSuffix("line 50"))
        scrollUp(terminal, rows: 20)
        let seen = terminal.visibleText
        XCTAssertTrue(seen.hasPrefix("line 2"), seen)
        terminal.append("\r\n\(lines(51...70))".bytes)
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertEqual(terminal.visibleText, seen)
        terminal.press(.enter)
        XCTAssertTrue(terminal.visibleText.hasSuffix("line 70"), terminal.visibleText)
    }

    func testAWideScreenKeepsItsPositionSideways() {
        let terminal = terminal(100, 10, visible: TermSize(cols: 30, rows: 10), lines(1...30))
        terminal.contentOffset.x = 100
        terminal.append("\r\nmore".bytes)
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertEqual(terminal.contentOffset.x, 100)
    }

    func testProgramsThatScrollThemselvesGetTheMovement() {
        let terminal = terminal(20, 10, lines(1...30))
        XCTAssertFalse(terminal.programScrolls)
        terminal.append("\u{1b}[?1049h".bytes)
        XCTAssertTrue(terminal.programScrolls)
        terminal.scrollProgram(up: true, at: .zero)
        terminal.append("\u{1b}[?1000h\u{1b}[?1006h".bytes)
        terminal.scrollProgram(up: false, at: CGPoint(x: terminal.cellDimension.width * 2.5, y: terminal.lineHeight * 3.5))
        XCTAssertEqual(sent, ["\u{1b}[A", "\u{1b}[<65;3;4M"])
    }

    /// 20 columns, 10 lines in view and this many on the screen.
    private func touched(rows: Int = 10, history: Int = 5000, _ text: String) -> TouchedTerminal {
        let options = TerminalOptions(scrollback: history)
        let terminal = TouchedTerminal(frame: .zero, font: .monospacedSystemFont(ofSize: 12, weight: .regular), options: options)
        terminal.sizedByHost = true
        terminal.contentInsetAdjustmentBehavior = .never
        terminal.frame.size = CGSize(width: 20.5 * terminal.cellDimension.width, height: 10.5 * terminal.cellDimension.height)
        terminal.layoutIfNeeded()
        terminal.startOver(cols: 20, rows: rows)
        terminal.feed(text: text)
        terminal.updateDisplay(notifyAccessibility: false)
        return terminal
    }

    private func drag(_ terminal: TouchedTerminal, lines: CGFloat) {
        terminal.touched = true
        terminal.contentOffset.y -= lines * terminal.lineHeight
        terminal.touched = false
    }

    private func feed(_ terminal: TerminalView, _ text: String) {
        terminal.feed(text: text)
        terminal.updateDisplay(notifyAccessibility: false)
    }

    func testAFullHistoryDoesNotMoveTheTextUnderTheFinger() {
        for coasting in [false, true] {
            let terminal = touched(history: 100, lines(1...300))
            drag(terminal, lines: 30)
            let seen = terminal.visibleText
            terminal.touched = !coasting
            terminal.coasting = coasting
            feed(terminal, "\r\n\(lines(301...320))")
            XCTAssertEqual(terminal.visibleText, seen)
            terminal.contentOffset.y -= 0.1
            terminal.touched = false
            terminal.coasting = false
            feed(terminal, "\r\nx")
            XCTAssertEqual(terminal.visibleText, seen)
        }
    }

    func testMomentumPastTheCursorGoesOnReading() {
        let terminal = touched(rows: 30, lines(1...100) + "\u{1b}[20;1H")
        terminal.touched = true
        terminal.contentOffset.y = terminal.maxContentOffsetY() - terminal.lineHeight
        terminal.touched = false
        terminal.coasting = true
        for _ in 0..<30 { terminal.contentOffset.y -= terminal.lineHeight * 0.8 }
        terminal.coasting = false
        let seen = terminal.visibleText
        feed(terminal, "x")
        XCTAssertEqual(terminal.visibleText, seen)
    }

    func testTheCursorPassingByDoesNotEndReading() {
        let terminal = touched(rows: 30, lines(1...100))
        drag(terminal, lines: 20)
        let seen = terminal.visibleText
        for output in ["\u{1b}[H", "\u{1b}[2K", "line 71", "\u{1b}[30;1Hprompt"] { feed(terminal, output) }
        XCTAssertEqual(terminal.visibleText, seen)
    }

    func testScrolledBackDownFollowsAgain() {
        let terminal = touched(lines(1...100))
        drag(terminal, lines: 20)
        feed(terminal, "\r\nx")
        drag(terminal, lines: -30)
        feed(terminal, "\r\n\(lines(101...120))")
        XCTAssertTrue(terminal.visibleText.hasSuffix("line 120"), terminal.visibleText)
    }

    // MARK: Selecting

    func testScrollingWhileSelectingStaysThere() {
        let terminal = touched(lines(1...100))
        terminal.selection.setSelection(start: Position(col: 0, row: 95), end: Position(col: 4, row: 95))
        terminal.scrollWhileSelecting(by: -5 * terminal.lineHeight)
        let seen = terminal.visibleText
        XCTAssertTrue(seen.contains("line 86\n"), seen)
        feed(terminal, "x")
        XCTAssertEqual(terminal.visibleText, seen)
    }

    func testTheSelectionStaysInViewAfterScrollingDown() {
        let terminal = touched(lines(1...100))
        drag(terminal, lines: 5)
        terminal.selection.setSelection(start: Position(col: 0, row: 92), end: Position(col: 4, row: 92))
        drag(terminal, lines: -5)
        let seen = terminal.visibleText
        feed(terminal, "\r\n\(lines(101...120))")
        XCTAssertEqual(terminal.visibleText, seen)
        drag(terminal, lines: -30)
        terminal.selection.selectNone()
        feed(terminal, "\r\nend")
        XCTAssertTrue(terminal.visibleText.hasSuffix("end"), terminal.visibleText)
    }

    func testWideCharactersAreSelectedWhole() {
        let terminal = terminal(20, 5, "中文")
        let width = terminal.cellDimension.width
        XCTAssertEqual([0.8, 1.2, 1.8, 2.8, 3.2].map { terminal.selectionBoundary(at: CGPoint(x: $0 * width, y: 1)).col }, [0, 2, 2, 2, 4])
    }

    func testOutputElsewhereKeepsTheSelection() {
        let terminal = terminal(20, 10, "first\r\nsecond")
        terminal.selection.setSelection(start: Position(col: 0, row: 0), end: Position(col: 5, row: 0))
        XCTAssertEqual(terminal.getSelection(), "first")
        terminal.append("\r\nmore\u{1b}[?1000h".bytes)
        XCTAssertEqual(terminal.getSelection(), "first")
        terminal.append("\u{1b}[HFIRST".bytes)
        XCTAssertFalse(terminal.selection.active)
    }

    func testTheViewStaysWhileTextIsSelected() {
        let terminal = terminal(20, 10, lines(1...20))
        let seen = terminal.visibleText
        terminal.selection.setSelection(start: Position(col: 0, row: 12), end: Position(col: 7, row: 12))
        terminal.append("\r\n\(lines(21...40))".bytes)
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertEqual(terminal.visibleText, seen)
        XCTAssertEqual(terminal.getSelection(), "line 13")
        terminal.selection.selectNone()
        terminal.updateDisplay(notifyAccessibility: false)
        XCTAssertTrue(terminal.visibleText.hasSuffix("line 40"), terminal.visibleText)
    }

    func testTheLastColumnCanBeSelected() {
        let terminal = terminal(5, 3, "abcde\r\n中文x")
        terminal.selection.setSelection(start: Position(col: 3, row: 0), end: terminal.selectionBoundary(at: CGPoint(x: 1000, y: 1)))
        XCTAssertEqual(terminal.getSelection(), "de")
        terminal.selection.selectWordOrExpression(at: Position(col: 1, row: 1), in: terminal.getTerminal().displayBuffer)
        XCTAssertEqual(terminal.getSelection()?.contains("中文"), true)
    }

    func testALongPressSelectsAWord() {
        let terminal = terminal(20, 5, "ab 你好, x")
        var menus = 0
        terminal.onMenu = { if $0 != nil { menus += 1 } }
        for (col, expected) in [(0, "ab"), (4, "你好"), (7, ","), (15, nil)] as [(Int, String?)] {
            terminal.selectWord(at: Position(col: col, row: 0), or: .zero)
            XCTAssertEqual(terminal.selection.active ? terminal.getSelection() : nil, expected)
        }
        XCTAssertEqual(menus, 4)
        XCTAssertFalse(terminal.isFirstResponder)
    }

    func testAClosedTerminalIsReleased() {
        weak var released: RemoteTerminal?
        autoreleasepool {
            let terminal = terminal(20, 5, "x")
            released = terminal
            terminal.close()
        }
        RunLoop.main.run(until: .now + 0.2)
        XCTAssertNil(released)
    }

    // MARK: Typing

    func testPastedTextCannotEndThePaste() {
        let terminal = terminal(20, 5, "\u{1b}[?2004h")
        UIPasteboard.general.string = "a\u{1b}[201~\nrm"
        terminal.paste(nil)
        XCTAssertEqual(sent.joined(), "\u{1b}[200~a[201~\rrm\u{1b}[201~")
    }

    func testQuickKeysSendWhatAKeyboardWould() {
        let codes = Dictionary(uniqueKeysWithValues: QuickKey.allCases.map { ($0.label, $0.code(applicationCursor: false)) })
        XCTAssertEqual(codes, [
            "Esc": "\u{1b}", "Tab": "\t", "Shift+Tab": "\u{1b}[Z", "Ctrl+C": "\u{3}",
            "↑": "\u{1b}[A", "↓": "\u{1b}[B", "←": "\u{1b}[D", "→": "\u{1b}[C",
            "回车": "\r", "1": "1", "2": "2", "3": "3",
        ])
        XCTAssertEqual(QuickKey.down.code(applicationCursor: true), "\u{1b}OB")
    }
}
