import XCTest

/// Against the host with invented sessions that scripts/test-mobile-ios.sh starts.
final class SessionUITests: XCTestCase {
    private let app = XCUIApplication()
    private var hostName = ""

    override func setUpWithError() throws {
        continueAfterFailure = false
        let port = try XCTUnwrap(ProcessInfo.processInfo.environment["SSHR_FAKE_PORT"], "run scripts/test-mobile-ios.sh")
        XCUIDevice.shared.orientation = .portrait
        app.launch()
        // The app may come back to the host it showed last.
        for _ in 0..<2 where !app.buttons["添加电脑"].waitForExistence(timeout: 3) { back() }
        hostName = "测试 \(UUID().uuidString.prefix(4))"
        addHost(port: port)
    }

    // MARK: Steps

    private func addHost(port: String) {
        app.buttons["添加电脑"].tap()
        XCTAssertFalse(app.buttons["保存"].isEnabled)
        fill(app.textFields["名称（可不填）"], hostName)
        fill(app.textFields["地址"], "127.0.0.1")
        fill(app.textFields["端口"], port, replacing: 2)
        fill(app.textFields["用户名"], "me")
        app.buttons["用密码登录"].tap()
        fill(app.secureTextFields["密码"], "right")
        app.buttons["保存"].tap()
        // iOS offers to keep the password for other apps too.
        let deadline = Date.now + 15
        let later = app.buttons["以后"]
        while Date.now < deadline && !(later.exists && later.isHittable) { usleep(200_000) }
        sleep(1)
        later.tap()
        XCTAssertTrue(later.waitForNonExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts[hostName].waitForExistence(timeout: 5))
    }

    private func fill(_ field: XCUIElement, _ text: String, replacing old: Int = 0) {
        // On the right, so that the cursor is behind the text.
        field.coordinate(withNormalizedOffset: CGVector(dx: 0.95, dy: 0.5)).tap()
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: old) + text)
    }

    private func connect() {
        app.staticTexts[hostName].tap()
        let question = app.alerts["第一次连接这台电脑"]
        // The first tap is lost while the prompt about the password disappears.
        if !question.waitForExistence(timeout: 10) { app.staticTexts[hostName].tap() }
        XCTAssertTrue(question.waitForExistence(timeout: 10))
        app.alerts.buttons["信任并连接"].tap()
        XCTAssertTrue(app.staticTexts["整理测试"].waitForExistence(timeout: 10))
    }

    private func openClaude() {
        connect()
        app.staticTexts["整理测试"].tap()
        waitForTerminal("会话 1 就绪")
    }

    private func back() { app.navigationBars.buttons.firstMatch.tap() }

    private var terminal: XCUIElement { app.descendants(matching: .any)["terminal"] }
    private var input: XCUIElement { app.descendants(matching: .any)["input"] }
    private var terminalText: String { terminal.value as? String ?? "" }

    private func waitForTerminal(_ text: String, timeout: TimeInterval = 10, file: StaticString = #filePath, line: UInt = #line) {
        let deadline = Date.now + timeout
        while !(terminal.exists && terminalText.contains(text)) {
            guard Date.now < deadline else { return XCTFail("no “\(text)” in:\n\(terminalText)", file: file, line: line) }
            usleep(200_000)
        }
    }

    private func openKeyboard() {
        let shown = app.buttons["收起键盘"]
        terminal.tap()
        // A tap right after the screen turned may be lost.
        if !shown.waitForExistence(timeout: 5) { terminal.tap() }
        XCTAssertTrue(shown.waitForExistence(timeout: 5))
    }

    private func screenshot(_ title: String) {
        let attachment = XCTAttachment(screenshot: app.screenshot())
        attachment.name = title
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    // MARK: Tests

    func testListAndNewSession() {
        connect()
        screenshot("sessions")
        app.swipeUp()
        XCTAssertTrue(app.staticTexts["修复登录页"].waitForExistence(timeout: 5))
        XCTAssertFalse(app.staticTexts["重构解析器的历史"].exists, "it is running elsewhere")
        app.swipeDown()
        app.buttons["新建终端"].tap()
        waitForTerminal("new")
        app.buttons["Ctrl+C"].tap()
        back()
        XCTAssertTrue(app.staticTexts["session 7"].waitForExistence(timeout: 5))
        app.buttons["结束并关闭会话"].firstMatch.tap()
        app.alerts.buttons["结束会话"].tap()
        XCTAssertTrue(app.staticTexts["session 7"].waitForNonExistence(timeout: 5))
    }

    func testChoosingADirectory() {
        connect()
        app.buttons["新建 Claude 会话"].tap()
        app.buttons["/a"].tap()
        XCTAssertEqual(app.textFields["directory"].value as? String, "/a")
        app.buttons["浏览子目录"].tap()
        XCTAssertTrue(app.buttons["↑ 上一级"].waitForExistence(timeout: 5))
        app.buttons["b"].tap()
        XCTAssertTrue(app.staticTexts["/a/b"].waitForExistence(timeout: 5))
        screenshot("directories")
        app.buttons["取消"].tap()
        XCTAssertTrue(app.buttons["新建终端"].waitForExistence(timeout: 5))
    }

    func testTypingAndSending() {
        openClaude()
        screenshot("terminal")
        app.buttons["Esc"].tap()
        waitForTerminal("> ^")
        input.tap()
        input.typeText("hello")
        app.buttons["发送"].tap()
        waitForTerminal("hello\n>")
        XCTAssertFalse(app.buttons["发送"].isEnabled)

        openKeyboard()
        app.typeText("abc")
        waitForTerminal("> abc")
        screenshot("keyboard")
        app.buttons["收起键盘"].tap()
        XCTAssertTrue(app.buttons["收起键盘"].waitForNonExistence(timeout: 5))
        waitForTerminal("> abc")
    }

    func testScrollingAndSelecting() {
        openClaude()
        terminal.swipeDown()
        terminal.swipeDown()
        XCTAssertFalse(terminalText.contains("就绪"), terminalText)
        let seen = terminalText
        sleep(1)
        XCTAssertEqual(terminalText, seen)
        screenshot("history")
        for _ in 0..<4 { terminal.swipeUp(velocity: .fast) }
        waitForTerminal("就绪")

        terminal.coordinate(withNormalizedOffset: CGVector(dx: 0.02, dy: 0.3)).press(forDuration: 1)
        let copy = app.menuItems["拷贝"].exists ? app.menuItems["拷贝"] : app.buttons["拷贝"]
        XCTAssertTrue(copy.waitForExistence(timeout: 5))
        screenshot("selection")
        XCTAssertFalse(app.buttons["收起键盘"].exists)
        copy.tap()
        openKeyboard()
        input.press(forDuration: 1.5)
        app.menuItems["粘贴"].tap()
        XCTAssertEqual(input.value as? String, "第")
    }

    func testTextSentOfflineArrivesLater() {
        openClaude()
        input.tap()
        input.typeText("offline")
        app.buttons["发送"].tap()
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH '重连中'")).firstMatch.waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["Esc"].isEnabled)
        input.tap()
        input.typeText("later")
        app.buttons["发送"].tap()
        XCTAssertTrue(app.staticTexts["已保存，恢复连接后自动发送。"].exists)
        screenshot("offline")
        waitForTerminal("> later", timeout: 40)
    }

    func testComingBackAfterTheAppWasEnded() {
        openClaude()
        input.tap()
        input.typeText("draft")
        XCUIDevice.shared.press(.home)
        app.terminate()
        app.launch()
        waitForTerminal("会话 1 就绪", timeout: 20)
        XCTAssertEqual(input.value as? String, "draft")
    }

    func testRotation() {
        openClaude()
        XCUIDevice.shared.orientation = .landscapeLeft
        defer { XCUIDevice.shared.orientation = .portrait }
        waitForTerminal("会话 1 就绪")
        openKeyboard()
        app.typeText("wide")
        waitForTerminal("> wide")
        screenshot("landscape")
    }

    func testRestartAndHistory() {
        connect()
        app.swipeUp()
        app.staticTexts["编译"].tap()
        XCTAssertTrue(app.staticTexts["会话已结束"].waitForExistence(timeout: 5))
        app.buttons["恢复"].tap()
        XCTAssertTrue(app.staticTexts["会话已结束"].waitForNonExistence(timeout: 5))
        app.buttons["Esc"].tap()
        waitForTerminal("> ^")
        back()
        app.staticTexts["整理测试的历史"].tap()
        waitForTerminal("会话 1 就绪")
    }

    /// The entries on screen, all from the same moment, and whether the last one is among them.
    private func visibleEntries(_ list: XCUIElement) throws -> (texts: [String], atEnd: Bool) {
        let root = try list.snapshot()
        func texts(_ element: XCUIElementSnapshot) -> [XCUIElementSnapshot] {
            (element.elementType == .staticText ? [element] : []) + element.children.flatMap(texts)
        }
        let all = texts(root).sorted { $0.frame.minY < $1.frame.minY }
        // There are also some outside of the screen.
        let visible = all.filter { root.frame.contains($0.frame) }
        return (visible.map { "\($0.label) at \($0.frame.minY.rounded())" }, all.last.map { root.frame.contains($0.frame) } ?? false)
    }

    private func openElsewhere(_ title: String) {
        app.staticTexts[title].firstMatch.tap()
        XCTAssertTrue(app.staticTexts["只读进度，不是原终端画面；回复写完一段才会出现"].waitForExistence(timeout: 5))
    }

    private func continueSession() {
        app.buttons["继续会话"].tap()
        app.buttons["结束原来的并继续"].tap()
        XCTAssertTrue(app.buttons["正在结束原来的 claude…"].waitForExistence(timeout: 4))
    }

    func testProgressOfSessionsElsewhere() {
        connect()
        XCTAssertTrue(app.staticTexts["其他位置运行中"].exists)
        openElsewhere("整理依赖")
        XCTAssertTrue(app.staticTexts["由 t3-code 启动，只能查看"].exists)
        XCTAssertFalse(app.buttons["继续会话"].isEnabled)
        XCTAssertTrue(app.staticTexts["对话的最后一段"].waitForExistence(timeout: 5))
        XCTAssertTrue(app.staticTexts["对话的最后一段"].isHittable, "starts at the end")
        // The gesture of the system.
        app.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0.5))
            .press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.9, dy: 0.5)))
        XCTAssertTrue(app.staticTexts["其他位置运行中"].waitForExistence(timeout: 5))

        openElsewhere("不肯退出")
        // The question follows what the session is doing.
        app.buttons["继续会话"].tap()
        let busy = app.staticTexts.matching(NSPredicate(format: "label CONTAINS '它正在忙'")).firstMatch
        XCTAssertTrue(busy.waitForExistence(timeout: 12))
        XCTAssertTrue(busy.waitForNonExistence(timeout: 12))
        screenshot("question")
        app.buttons["取消"].tap()
        XCTAssertTrue(busy.waitForNonExistence(timeout: 5))
        continueSession()
        let refused = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH '原来的 claude 还没有退出'")).firstMatch
        XCTAssertTrue(refused.waitForExistence(timeout: 10))
        XCTAssertTrue(app.buttons["继续会话"].isEnabled)
        screenshot("refused")
    }

    func testContinuingASessionFromElsewhere() throws {
        connect()
        openElsewhere("重构解析器")
        let news = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH '新进展'"))
        XCTAssertTrue(news.firstMatch.waitForExistence(timeout: 5))
        sleep(25)
        let list = app.tables["progress"]
        XCTAssertTrue(try visibleEntries(list).atEnd, "follows new entries")
        screenshot("progress")

        list.swipeDown()
        sleep(2)
        let seen = try visibleEntries(list)
        XCTAssertFalse(seen.atEnd)
        sleep(3)
        XCTAssertEqual(try visibleEntries(list).texts, seen.texts)
        screenshot("earlier progress")
        for _ in 0..<3 { list.swipeUp(velocity: .fast) }
        sleep(3)
        XCTAssertTrue(try visibleEntries(list).atEnd, "follows again at the end")

        continueSession()
        waitForTerminal("就绪")
        screenshot("continued")
        back()
        XCTAssertTrue(app.staticTexts["重构解析器"].waitForExistence(timeout: 5))
        XCTAssertEqual(app.staticTexts.matching(identifier: "重构解析器").count, 1)
        // The host starts over, for other tests.
        app.buttons["结束并关闭会话"].firstMatch.tap()
        app.alerts.buttons["结束会话"].tap()
        // It is gone here before the host lists it elsewhere again.
        XCTAssertTrue(app.staticTexts["重构解析器"].waitForExistence(timeout: 5))
        XCTAssertEqual(app.staticTexts.matching(identifier: "重构解析器").count, 1)
    }

    func testRemovingAHost() {
        app.buttons["修改或删除“\(hostName)”"].tap()
        app.buttons["删除"].tap()
        app.alerts.buttons["删除"].tap()
        XCTAssertTrue(app.staticTexts[hostName].waitForNonExistence(timeout: 5))
        app.buttons["开源许可"].tap()
        XCTAssertTrue(app.staticTexts["SSHRemote 使用了下列开源软件。"].waitForExistence(timeout: 5))
    }
}
