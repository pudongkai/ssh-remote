// Added for SSHRemote.
#if os(iOS)
import UIKit

/// A terminal whose program runs on another computer that decides the size of the screen. The screen may have more
/// columns and rows than fit into the view, which scrolls over it. At the bottom the view follows the cursor;
/// scrolled up or while text is selected, it stays on the same lines.
extension TerminalView {
    /// Starts over with an empty screen of this size. What the view shows afterwards does not depend on what it was
    /// fed before.
    public func startOver(cols: Int, rows: Int) {
        selection.active = false
        disableSelectionPanGesture()
        disableMousePanGesture()
        search.invalidate()
        let old = terminal!
        var options = old.options
        options.cols = cols
        options.rows = rows
        terminal = Terminal(delegate: self, options: options)
        terminal.foregroundColor = old.foregroundColor
        terminal.backgroundColor = old.backgroundColor
        selection = SelectionService(terminal: terminal)
        search = SearchService(terminal: terminal)
        accessibility.invalidate()
        caretView?.style = options.cursorStyle
        heldBySelection = false
        resetManualScrollTracking()
        updateScroller()
        queuePendingDisplay()
    }

    /// Follows a change of the size of the program's screen.
    public func setHostSize(cols: Int, rows: Int) {
        guard cols != terminal.cols || rows != terminal.rows else { return }
        selection.active = false
        terminal.resize(cols: cols, rows: rows)
        accessibility.invalidate()
        search.invalidate()
        updateScroller()
        queuePendingDisplay()
    }

    /// Back to where the program writes.
    public func scrollToCursor() {
        guard !heldBySelection else { return }
        resetManualScrollTracking()
        updateScroller()
    }

    /// The program takes scrolling itself: with the mouse, or, on the alternate screen, which has no history, with
    /// the arrow keys. An alternate screen higher than the view is scrolled like any other.
    public var programScrolls: Bool {
        guard !selection.active else { return false }
        return terminal.mouseMode != .off || (terminal.isDisplayBufferAlternate && maxContentOffsetY() == 0)
    }

    /// Scrolls the program by one line. `point` is where the finger is.
    public func scrollProgram(up: Bool, at point: CGPoint) {
        guard terminal.mouseMode != .off else {
            up ? sendKeyUp() : sendKeyDown()
            return
        }
        let col = Int(point.x / cellDimension.width)
        let row = Int(point.y / cellDimension.height) - terminal.displayBuffer.yBase
        let button = terminal.encodeButton(button: up ? 4 : 5, release: false, shift: false, meta: false, control: false)
        terminal.sendEvent(
            buttonFlags: button, x: max(0, min(col, terminal.cols - 1)), y: max(0, min(row, terminal.rows - 1)),
            pixelX: max(0, Int(point.x)), pixelY: max(0, Int(point.y - CGFloat(terminal.displayBuffer.yBase) * cellDimension.height)))
    }

    /// Height of a line.
    public var lineHeight: CGFloat { cellDimension.height }

    /// The lines that can be seen now, without the spaces at their ends.
    public var visibleText: String {
        let buffer = terminal.displayBuffer
        // Lines cut off at an edge do not count, except for rounding errors.
        let first = max(0, Int((contentOffset.y / cellDimension.height - 0.1).rounded(.up)))
        let last = min(buffer.lines.count, Int((contentOffset.y + bounds.height) / cellDimension.height + 0.1))
        guard first < last else { return "" }
        return (first..<last).map { row in
            buffer.lines[row].translateToString(trimRight: true, skipNullCellsFollowingWide: true) { self.terminal.getCharacter(for: $0) }
        }.joined(separator: "\n")
    }

    /// The view or the font changed.
    func fitToHostSize() {
        guard bounds.width > 0, bounds.height > 0 else { return }
        updateScroller()
        let fitting = (cols: Int(bounds.width / cellDimension.width), rows: Int(bounds.height / cellDimension.height))
        guard fitting.cols > 0, fitting.rows > 0, fittingSize == nil || fittingSize! != fitting else { return }
        fittingSize = fitting
        onFittingSizeChanged?(fitting.cols, fitting.rows)
    }

    /// The position at the bottom: keeps the cursor in view if the screen is higher than the view.
    func followingOffsetY() -> CGFloat {
        let buffer = terminal.displayBuffer
        let screenTop = CGFloat(buffer.yBase) * cellDimension.height
        let cursorBottom = CGFloat(buffer.yBase + min(buffer.y + 1, buffer.rows)) * cellDimension.height
        return min(max(screenTop, cursorBottom - bounds.height), maxContentOffsetY())
    }

    func maxContentOffsetX() -> CGFloat {
        max(0, contentSize.width - bounds.width)
    }

    /// Whether the view is where it would be if it followed the cursor.
    private var isAtCursor: Bool {
        !selection.active && abs(offsetInContent - followingOffsetY()) <= cellDimension.height / 2
    }

    /// Without the bounce past the ends.
    private var offsetInContent: CGFloat {
        min(max(contentOffset.y, 0), maxContentOffsetY())
    }

    /// The position changed, but not because of output.
    func userScrolled() {
        let down = contentOffset.y > lastOffsetY
        lastOffsetY = contentOffset.y
        // Momentum that carries the view up past the cursor goes on.
        if isAtCursor && (isTracking || (isDecelerating && down)) {
            follow()
        } else if isTracking || (userScrolling && isDecelerating) {
            readHere()
        }
    }

    private func follow() {
        let buffer = terminal.displayBuffer
        terminal.setViewYDisp(max(0, buffer.lines.count - buffer.rows))
        setManualScrolling(false)
    }

    /// Stays on the lines that are in view now.
    private func readHere() {
        let buffer = terminal.displayBuffer
        let y = offsetInContent
        // The offset may be a rounding error away from the edge of a line.
        let row = max(0, min(buffer.lines.count - buffer.rows, Int(y / cellDimension.height + 0.01)))
        terminal.setViewYDisp(row)
        setManualScrolling(true)
        manualScrollOffsetWithinRow = y - CGFloat(row) * cellDimension.height
    }

    /// Feeds output without moving the lines that the user reads or selects.
    func keepingPlace(_ feed: () -> Void) {
        guard sizedByHost else { return keepingSelection(feed) }
        let row = terminal.displayBuffer.yDisp
        keepingSelection(feed)
        // A full history loses its oldest lines. While the view moves, `updateScroller` leaves the position alone.
        let lost = row - terminal.displayBuffer.yDisp
        if userScrolling && lost > 0 && (isTracking || isDecelerating) {
            contentOffset.y = max(0, contentOffset.y - CGFloat(lost) * cellDimension.height)
        }
    }

    /// Drops the selection if its text changes.
    private func keepingSelection(_ feed: () -> Void) {
        guard selection.active else { return feed() }
        let selected = selection.getSelectedText()
        feed()
        if selection.active && selection.getSelectedText() != selected {
            selection.selectNone()
        }
    }

    /// New output must not move the text away from the finger that selects it.
    func holdWhileSelecting() {
        if selection.active && !userScrolling {
            heldBySelection = true
            readHere()
        } else if !selection.active && heldBySelection {
            heldBySelection = false
            resetManualScrollTracking()
        } else if !selection.active && userScrolling && isAtCursor {
            // The user had scrolled down to the cursor with text selected.
            follow()
        }
    }

    /// Selects the word or, between words, offers the menu at `point` without a selection.
    func selectWord(at position: Position, or point: CGPoint) {
        selection.selectWordOrExpression(at: position, in: terminal.displayBuffer)
        if selection.start == selection.end {
            // Punctuation.
            let width = max(1, Int(terminal.displayBuffer.getChar(atBufferRelative: position).width))
            selection.setSelection(start: position, end: Position(col: position.col + width, row: position.row))
        }
        selection.selectionMode = .character
        if selection.getSelectedText().allSatisfy(\.isWhitespace) {
            selection.selectNone()
            showContextMenu(forRegion: makeContextMenuRegionForTap(point: point), pos: position)
        } else {
            enableSelectionPanGesture()
            showContextMenu(forRegion: makeContextMenuRegionForSelection(), pos: position)
        }
        queuePendingDisplay()
    }

    func hideContextMenu() {
        if sizedByHost { onMenu?(nil) } else { UIMenuController.shared.hideMenu() }
    }

    /// The gap between two characters that is nearest to a point.
    func selectionBoundary(at point: CGPoint) -> Position {
        let buffer = terminal.displayBuffer
        let row = max(0, min(Int(point.y / cellDimension.height), buffer.lines.count - 1))
        let col = max(0, min(Int((point.x / cellDimension.width).rounded()), terminal.cols))
        guard col > 0, col < terminal.cols, buffer.lines[row][col].code == 0, buffer.lines[row][col - 1].width == 2 else {
            return Position(col: col, row: row)
        }
        // In the middle of a wide character.
        return Position(col: point.x < CGFloat(col) * cellDimension.width ? col - 1 : col + 1, row: row)
    }

    /// Goes on scrolling and selecting while the finger is above or below the view.
    func scrollWhileSelecting(_ gesture: UIPanGestureRecognizer) {
        // Output may have ended the selection.
        guard selection.active else { return stopSelectionTimer() }
        let y = gesture.location(in: self).y - contentOffset.y
        scrollWhileSelecting(by: y < 0 ? y : max(0, y - bounds.height))
        selection.pivotExtend(bufferPosition: selectionBoundary(at: gesture.location(in: self)))
        requestDisplay()
    }

    func scrollWhileSelecting(by distance: CGFloat) {
        contentOffset.y = min(max(contentOffset.y + distance, 0), maxContentOffsetY())
        readHere()
    }

    /// The end of the selection that a drag picks up, if it began at one.
    private func draggedEnd(_ gesture: UIPanGestureRecognizer) -> Position? {
        guard selection.active else { return nil }
        let location = gesture.location(in: self), moved = gesture.translation(in: self)
        let from = CGPoint(x: location.x - moved.x, y: location.y - moved.y)
        func distance(_ end: Position) -> CGFloat {
            let x = CGFloat(end.col) * cellDimension.width, y = (CGFloat(end.row) + 0.5) * cellDimension.height
            return max(abs(from.x - x), abs(from.y - y))
        }
        let nearest = [selection.start, selection.end].min { distance($0) < distance($1) }!
        return distance(nearest) <= 30 ? nearest : nil
    }

    func startDraggingSelection(_ gesture: UIPanGestureRecognizer) {
        guard let end = draggedEnd(gesture) else { return }
        selection.pivot = end == selection.start ? selection.end : selection.start
        selection.selectionMode = .character
    }

    /// Whether a drag that is about to be recognized may be. Scrolling and changing the selection exclude each other.
    public func mayBegin(_ gesture: UIGestureRecognizer) -> Bool {
        guard sizedByHost, let pan = gesture as? UIPanGestureRecognizer else { return true }
        if pan === panSelectionGesture { return draggedEnd(pan) != nil }
        return draggedEnd(pan) == nil
    }
}
#endif
