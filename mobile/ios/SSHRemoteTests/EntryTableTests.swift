import XCTest
@testable import SSHRemote

/// The list of a session's progress, in a window of its own.
@MainActor
final class EntryTableTests: XCTestCase {
    private let table = EntryTable()
    private var window: UIWindow!
    private var entries: [ProgressEntry] = []

    override func setUp() async throws {
        window = UIWindow(frame: CGRect(x: 0, y: 0, width: 400, height: 600))
        table.frame = window.bounds
        window.addSubview(table)
        window.isHidden = false
        add(0..<100)
    }

    override func tearDown() async throws { window.isHidden = true }

    /// Entries of one to five lines.
    private func add(_ ids: Range<Int>) {
        entries += ids.map { id in
            ProgressEntry(id: id, item: ProgressItem(at: 0, kind: .assistant, text: (0...id % 5).map { "line \($0)" }.joined(separator: "\n")))
        }
        show()
    }

    private func show() {
        table.show(entries)
        for _ in 0..<5 {
            table.layoutIfNeeded()
            RunLoop.main.run(until: Date.now + 0.01)
        }
    }

    private var atEnd: Bool { abs(table.contentSize.height - table.bounds.height - table.contentOffset.y) < 1 }

    /// Like a finger that moves the list by this much.
    private func drag(_ distance: CGFloat) {
        table.scrollViewWillBeginDragging(table)
        for _ in 0..<10 {
            table.contentOffset.y += distance / 10
            table.userMoved()
            table.layoutIfNeeded()
        }
        table.scrollViewDidEndDragging(table, willDecelerate: false)
        table.layoutIfNeeded()
    }

    func testFollowsNewEntries() {
        XCTAssertTrue(atEnd)
        add(100..<103)
        XCTAssertTrue(atEnd)
        table.frame.size = CGSize(width: 600, height: 300)
        show()
        XCTAssertTrue(atEnd, "after the screen turned")
    }

    func testManyEntriesAreShownQuickly() {
        let start = Date.now
        add(100..<300)
        XCTAssertLessThan(Date.now.timeIntervalSince(start), 2)
        print("200 entries: \(Date.now.timeIntervalSince(start)) s")
    }

    func testStaysWhereTheUserHasScrolled() {
        drag(-1500)
        let seen = table.firstVisible()!
        for id in 100..<120 {
            add(id..<id + 1)
            XCTAssertEqual(table.firstVisible()!.id, seen.id)
            XCTAssertEqual(table.firstVisible()!.hidden, seen.hidden, accuracy: 1)
        }
        let cell = table.visibleCells[1]
        XCTAssertEqual(cell.systemLayoutSizeFitting(CGSize(width: 400, height: 0), withHorizontalFittingPriority: .required, verticalFittingPriority: .fittingSizeLevel).height, cell.frame.height, accuracy: 1)
        entries.removeFirst(30)
        show()
        XCTAssertEqual(table.firstVisible()!.id, seen.id, "the oldest were dropped")
        XCTAssertEqual(table.firstVisible()!.hidden, seen.hidden, accuracy: 1)
        table.frame.size.width = 250
        show()
        XCTAssertEqual(table.firstVisible()!.id, seen.id, "the screen turned")
        drag(table.contentSize.height - table.bounds.height - table.contentOffset.y)
        add(120..<121)
        XCTAssertTrue(atEnd)
    }

    func testEntriesAddedUnderTheFingerDoNotEndTheFollowing() {
        table.scrollViewWillBeginDragging(table)
        table.userMoved()
        entries.append(ProgressEntry(id: 100, item: entries[4].item))
        table.show(entries)
        table.userMoved()
        table.scrollViewDidEndDragging(table, willDecelerate: false)
        show()
        XCTAssertTrue(atEnd)
    }
}
