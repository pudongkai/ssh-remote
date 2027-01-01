import XCTest
@testable import SSHRemote

extension String {
    var bytes: Data { Data(utf8) }
}

private extension OpenSession {
    func onViewSize(_ cols: Int, _ rows: Int) { onViewSize(TermSize(cols: cols, rows: rows)) }
}

private extension HostController {
    func online() { onState(.connected(hostVersion: "0.4.1", homeDir: "/Users/me", user: "me")) }
    func offline() { onState(.reconnecting(reason: "连接已断开")) }
    func screenText() -> String { open!.terminal.allText }
}

@MainActor
final class HostControllerTests: XCTestCase {
    private let client = FakeClient()
    private let mainThread = DirectThread()
    private let drafts = Drafts(MemoryKeyValue(), hostId: "h")
    private var trusted: [String] = []
    private var listener: Listener!

    private func controller(openFirst: UInt64? = nil) -> HostController {
        let host = Host(id: "h", name: "", address: "mac", port: 22, user: "me", auth: .key)
        return HostController(
            host: host, drafts: drafts, mainThread: mainThread, openFirst: openFirst, fontSize: { 12 },
            onTrusted: { self.trusted.append($0) },
            makeClient: {
                self.listener = $0
                return self.client
            })
    }

    /// Connected, with one running session of 40x20 on screen, whose view fits as much.
    private func withOpenSession(_ kind: SessionKind = .shell) -> HostController {
        let controller = self.controller()
        controller.online()
        controller.onSessions([sessionInfo(1, kind: kind)])
        controller.openSession(1)
        controller.open!.onViewSize(40, 20)
        controller.onSnapshot(1, "\u{1b}c\u{1b}[3Jready".bytes)
        client.calls = []
        return controller
    }

    func testFollowsASessionOnceTheSizeOfTheViewIsKnown() {
        let controller = self.controller()
        controller.online()
        controller.onSessions([sessionInfo(1)])
        controller.openSession(1)
        XCTAssertEqual(client.takeCalls(), ["history"])
        controller.open!.onViewSize(50, 25)
        XCTAssertEqual(client.takeCalls(), ["attach 1 50x25"])
        XCTAssertFalse(controller.open!.live)
        controller.onSnapshot(1, "\u{1b}c\u{1b}[3Jhello".bytes)
        controller.onOutput(1, " world".bytes)
        controller.onOutput(2, "another session".bytes)
        XCTAssertTrue(controller.open!.live)
        XCTAssertEqual(controller.screenText(), "hello world")
        XCTAssertEqual(controller.open!.terminal.size.cols, 50)
        controller.closeSession()
        XCTAssertEqual(client.takeCalls(), ["detach 1"])
    }

    func testOnlyTheLastOfManySizesIsSent() {
        let controller = withOpenSession()
        for rows in stride(from: 19, through: 10, by: -1) { controller.open!.onViewSize(40, rows) }
        XCTAssertEqual(client.takeCalls(), [])
        mainThread.elapse()
        XCTAssertEqual(client.takeCalls(), ["resize 1 40x10"])
        controller.open!.onViewSize(40, 20)
        controller.open!.onViewSize(40, 10)
        mainThread.elapse()
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testTheTerminalHasTheSizeTheHostReportsAndTakesOursBackInTheForeground() {
        let controller = withOpenSession()
        controller.onSessions([sessionInfo(1, .running, 120, 50)])
        XCTAssertEqual(controller.open!.terminal.size.cols, 120)
        controller.onForeground()
        XCTAssertEqual(client.takeCalls(), ["network", "resize 1 40x20"])
    }

    func testANewSessionIsShownWithoutAttachingAgain() {
        let controller = self.controller()
        controller.online()
        controller.chooseDirectory()
        controller.create(.claude, "/work")
        controller.onSessions([sessionInfo(3, .running, 48, 30)])
        controller.onOpened(sessionInfo(3, .running, 48, 30))
        XCTAssertFalse(controller.choosing)
        XCTAssertEqual(client.takeCalls(), ["history", "dirs -", "create claude /work - 48x30"])
        // The snapshot may arrive before the view is laid out.
        controller.onSnapshot(3, "\u{1b}c\u{1b}[3J$ ".bytes)
        controller.open!.onViewSize(60, 40)
        XCTAssertEqual(client.takeCalls(), ["resize 3 60x40"])
    }

    func testFinishedSessionsKeepTheirSizeAndLostOnesHaveNoPicture() {
        let controller = self.controller()
        controller.online()
        controller.onSessions([sessionInfo(1, .exited(code: 0), 100, 40), sessionInfo(2, .lost)])
        client.calls = []
        controller.openSession(1)
        controller.open!.onViewSize(40, 20)
        controller.onSnapshot(1, "\u{1b}cbye".bytes)
        XCTAssertEqual(controller.open!.terminal.size.cols, 100)
        controller.open!.onViewSize(40, 12)
        mainThread.elapse()
        controller.openSession(2)
        controller.open!.onViewSize(40, 20)
        XCTAssertEqual(client.takeCalls(), ["attach 1 40x20", "detach 1"])
        controller.restart(2)
        controller.onSessions([sessionInfo(2)])
        controller.onOpened(sessionInfo(2))
        controller.open!.onViewSize(40, 20)
        XCTAssertEqual(client.takeCalls(), ["restart 2"])
    }

    func testKeysAndAnswersOfTheTerminalReachTheSessionReplayedOnesDoNot() {
        let controller = withOpenSession()
        controller.press(.up)
        controller.onOutput(1, "\u{1b}[?1h\u{1b}[6n".bytes)
        controller.press(.up)
        XCTAssertEqual(client.takeCalls(), ["input 1 ^[A", "input 1 ^[1;6R", "input 1 ^OA"])
        controller.onSnapshot(1, "\u{1b}c\u{1b}[3J\u{1b}[6n\u{1b}[c".bytes)
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testSendingEmptiesTheInputBox() {
        let controller = withOpenSession()
        controller.write("ls\n")
        controller.submit()
        controller.onOutput(1, "\u{1b}[?2004h".bytes)
        controller.write("你好")
        controller.submit()
        controller.submit()
        XCTAssertEqual(client.takeCalls(), ["submit 1 ls false", "submit 1 你好 true"])
        XCTAssertEqual(controller.draft, "")
        XCTAssertEqual(drafts.get(1), "")
    }

    func testTextSentWithoutAConnectionSurvivesTheEndOfTheApp() {
        let controller = withOpenSession(.claude)
        controller.offline()
        XCTAssertFalse(controller.open!.live)
        controller.write("继续")
        controller.submit()
        controller.write("下一句")
        XCTAssertEqual(client.takeCalls(), ["submit 1 继续 true"])

        let next = self.controller(openFirst: 1)
        next.online()
        next.onSessions([sessionInfo(1)])
        XCTAssertEqual(next.draft, "继续\n下一句")
        XCTAssertNotNil(next.notice)
    }

    func testTextSentAfterTheReconnectIsNotReturnedLater() {
        let controller = withOpenSession()
        controller.offline()
        controller.write("make")
        controller.submit()
        controller.online()
        controller.onSessions([sessionInfo(1)])
        controller.onSnapshot(1, "\u{1b}c$ ".bytes)
        mainThread.elapse()
        XCTAssertNil(controller.notice)
        _ = self.controller()
        XCTAssertEqual(drafts.get(1), "")
    }

    func testUnsentTextGoesBackInFrontOfWhatIsBeingWritten() {
        let controller = withOpenSession()
        controller.write("b")
        controller.onUnsent(1, "a", maybeSent: true)
        XCTAssertEqual(controller.draft, "a\nb")
        XCTAssertNotNil(controller.notice)

        client.detached = ["waiting"]
        controller.closeSession()
        XCTAssertEqual(drafts.get(1), "a\nwaiting\nb")

        client.unconfirmed = [UnsentText(id: 1, text: "sent?")]
        controller.close()
        XCTAssertEqual(drafts.get(1), "a\nsent?\nwaiting\nb")
    }

    func testTextOfASessionThatIsGoneIsShownInstead() {
        let controller = withOpenSession()
        controller.onSessions([])
        controller.onUnsent(1, "a", maybeSent: false)
        XCTAssertNil(controller.open)
        XCTAssertEqual(controller.homeless, "a")
    }

    func testAFinishedSessionRefusesTextAndKeepsItInTheInputBox() {
        let controller = withOpenSession()
        client.submitAccepted = false
        controller.write("x")
        controller.submit()
        XCTAssertEqual(controller.draft, "x")
        XCTAssertNotNil(controller.notice)
    }

    func testAnswersDoNotTakeTheSizeFromAnotherDevice() {
        let controller = withOpenSession()
        controller.onSessions([sessionInfo(1, .running, 120, 50)])
        controller.onOutput(1, "\u{1b}[6n".bytes)
        XCTAssertEqual(client.takeCalls(), [])
        // A picture that replaces skipped output has the size of the session.
        controller.onSnapshot(1, "\u{1b}cx".bytes)
        XCTAssertEqual(controller.open!.terminal.size.cols, 120)
        controller.press(.one)
        XCTAssertEqual(client.takeCalls(), ["input 1 1"])
    }

    func testTextsComeBackInTheOrderTheyWereWritten() {
        let controller = withOpenSession()
        controller.write("c")
        controller.onUnsent(1, "a", maybeSent: true)
        controller.onUnsent(1, "b", maybeSent: true)
        XCTAssertEqual(controller.draft, "a\nb\nc")
        controller.write("c")
        client.detached = ["a", "b"]
        controller.closeSession()
        XCTAssertEqual(drafts.get(1), "a\nb\nc")
    }

    func testTextHandedBackWhileLeavingIsKept() {
        let controller = withOpenSession()
        controller.close()
        controller.onUnsent(1, "a", maybeSent: true)
        XCTAssertEqual(drafts.get(1), "a")
    }

    func testTheDraftAndTheErrorSurviveASessionClosedElsewhere() {
        let controller = withOpenSession()
        controller.write("long text")
        controller.onError(.claudeNotFound, "找不到 claude")
        controller.onSessions([])
        XCTAssertEqual(controller.homeless, "long text")
        XCTAssertEqual(controller.error, "找不到 claude")
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testOnlyOneSessionIsStartedAtATime() {
        let controller = self.controller()
        controller.online()
        client.calls = []
        controller.create(.shell, "/a")
        controller.create(.shell, "/a")
        XCTAssertEqual(client.takeCalls().count, 1)
        controller.onError(.io, "x")
        controller.create(.shell, "/a")
        XCTAssertEqual(client.takeCalls().count, 1)
    }

    func testALostSessionIsFollowedAgainWhenAnotherDeviceRestartsIt() {
        let controller = withOpenSession()
        controller.offline()
        controller.online()
        client.calls = []
        controller.onSessions([sessionInfo(1, .lost)])
        controller.onSessions([sessionInfo(1)])
        XCTAssertEqual(client.takeCalls(), ["history", "attach 1 40x20"])
    }

    /// The host refuses the second restart, and only its first asker is told about the new program.
    func testASessionThatAnotherDeviceRestartedFirstIsFollowed() {
        let controller = withOpenSession()
        controller.onSessions([sessionInfo(1, .lost)])
        controller.restart(1)
        controller.onSessions([sessionInfo(1)])
        client.calls = []
        controller.onError(.invalidRequest, "会话正在运行，不需要恢复")
        XCTAssertEqual(client.takeCalls(), ["attach 1 40x20"])
    }

    /// After a restart of the service the host has no picture of a session that had ended before.
    func testAnEndedSessionWithoutAPictureIsFollowedWhenAnotherDeviceRestartsIt() {
        let controller = withOpenSession()
        controller.offline()
        controller.online()
        controller.onSessions([sessionInfo(1, .exited(code: 0))])
        controller.onError(.invalidRequest, "这个会话的画面没有保留，请先恢复会话")
        client.calls = []
        controller.onSessions([sessionInfo(1)])
        XCTAssertEqual(client.takeCalls(), ["attach 1 40x20"])
    }

    /// The host still follows the session for us and sends the new picture by itself.
    func testAnEndedSessionWithAPictureIsNotAttachedAgainWhenItIsRestarted() {
        let controller = withOpenSession()
        controller.onSessions([sessionInfo(1, .exited(code: 0))])
        client.calls = []
        controller.onSessions([sessionInfo(1)])
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testOurOwnRestartOfASessionWithoutAPictureNeedsNoAttach() {
        let controller = withOpenSession()
        controller.offline()
        controller.online()
        controller.onSessions([sessionInfo(1, .exited(code: 0))])
        controller.onError(.invalidRequest, "这个会话的画面没有保留，请先恢复会话")
        controller.restart(1)
        client.calls = []
        controller.onSessions([sessionInfo(1)])
        controller.onOpened(sessionInfo(1))
        controller.open!.onViewSize(40, 20)
        XCTAssertEqual(client.takeCalls(), [])
    }

    /// The library attaches by itself then.
    func testAnEndedSessionRestartedDuringADisconnectIsNotAttachedTwice() {
        let controller = withOpenSession()
        controller.onSessions([sessionInfo(1, .exited(code: 0))])
        controller.offline()
        controller.online()
        client.calls = []
        controller.onSessions([sessionInfo(1)])
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testOpenSessionComesBackAfterAFailedLogin() {
        let controller = withOpenSession()
        controller.write("draft")
        controller.onState(.failed(failure: .authFailed, reason: "登录失败"))
        XCTAssertFalse(controller.open!.live)
        controller.connect()
        controller.online()
        controller.onSessions([sessionInfo(1)])
        controller.onSnapshot(1, "\u{1b}cback".bytes)
        XCTAssertTrue(controller.open!.live)
        XCTAssertEqual(controller.screenText(), "back")
        XCTAssertEqual(controller.draft, "draft")
    }

    func testTextSentJustBeforeTheAppEndsIsRecoveredOnce() {
        let controller = withOpenSession()
        controller.write("a")
        controller.submit()
        let next = self.controller()
        next.onSessions([sessionInfo(1)])
        next.openSession(1)
        XCTAssertEqual(next.draft, "a")
        XCTAssertNotNil(next.notice)
        next.closeSession()
        next.openSession(1)
        XCTAssertNil(next.notice)
    }

    func testTextHandedBackDoesNotMakeTheAppForgetOtherWaitingText() {
        let controller = withOpenSession()
        for text in ["a", "b"] {
            controller.write(text)
            controller.submit()
        }
        controller.onUnsent(1, "a", maybeSent: true)
        controller.write("")
        let next = self.controller()
        next.onSessions([sessionInfo(1)])
        next.openSession(1)
        XCTAssertEqual(next.draft, "b")
    }

    func testOlderUnconfirmedTextGoesBeforeTextThatWaited() {
        let controller = withOpenSession()
        client.detached = ["b"]
        client.unconfirmed = [UnsentText(id: 1, text: "a")]
        controller.close()
        XCTAssertEqual(drafts.get(1), "a\nb")
    }

    func testTheFirstPictureHasTheSizeOfTheAttach() {
        let controller = self.controller()
        controller.online()
        controller.onSessions([sessionInfo(1)])
        controller.openSession(1)
        controller.open!.onViewSize(40, 20)
        controller.open!.onViewSize(40, 10)
        mainThread.elapse()
        controller.onSnapshot(1, "\u{1b}c$ ".bytes)
        XCTAssertEqual(controller.open!.terminal.size.rows, 20)
    }

    func testErrorsGoToWhereTheRequestWasMade() {
        let controller = self.controller()
        controller.online()
        controller.chooseDirectory()
        controller.onError(.badDirectory, "目录不存在")
        XCTAssertEqual(controller.choosingError, "目录不存在")
        XCTAssertNil(controller.error)
        controller.cancelChoosing()
        controller.onError(.io, "失败")
        XCTAssertEqual(controller.error, "失败")
    }

    func testAnUnknownHostWaitsForTheAnswerOfTheUser() {
        let controller = self.controller()
        let listener = listener!
        for answer in [true, false] {
            let answered = expectation(description: "answered")
            DispatchQueue.global().async {
                XCTAssertEqual(listener.onHostKey(fingerprint: "SHA256:x"), answer)
                answered.fulfill()
            }
            let asked = expectation(for: NSPredicate { _, _ in controller.unknownHostKey != nil }, evaluatedWith: nil)
            wait(for: [asked], timeout: 5)
            XCTAssertEqual(controller.unknownHostKey, "SHA256:x")
            controller.trustHost(answer)
            wait(for: [answered], timeout: 5)
            XCTAssertNil(controller.unknownHostKey)
        }
        XCTAssertEqual(trusted, ["SHA256:x"])
        controller.close()
        let refused = expectation(description: "refused")
        DispatchQueue.global().async {
            XCTAssertFalse(listener.onHostKey(fingerprint: "SHA256:x"))
            refused.fulfill()
        }
        wait(for: [refused], timeout: 5)
    }

    func testALostControllerDoesNotBlockTheLibrary() {
        var controller: HostController? = self.controller()
        weak var released = controller
        controller = nil
        XCTAssertNil(released)
        XCTAssertFalse(listener.onHostKey(fingerprint: "SHA256:x"))
        listener.onState(state: .connecting)
    }

    func testTextHandedBackAfterTheScreensAreGoneIsKept() {
        var controller: HostController? = withOpenSession()
        weak var released = controller
        controller!.close()
        controller = nil
        listener.onUnsent(id: 1, text: "a", maybeSent: true)
        XCTAssertEqual(drafts.get(1), "a")
        mainThread.elapse()
        XCTAssertNil(released)
    }

    func testHistoryShowsASessionOnce() {
        let controller = self.controller()
        let item = HistoryItem(claudeSessionId: "a", cwd: "/", title: "new", updatedAt: 2, activeSession: nil)
        controller.onHistory([item, HistoryItem(claudeSessionId: "a", cwd: "/", title: "old", updatedAt: 1, activeSession: nil)])
        XCTAssertEqual(controller.history, [item])
    }

    func testNothingChangesAfterLeavingTheHost() {
        let controller = withOpenSession()
        let open = controller.open!
        controller.close()
        XCTAssertEqual(client.takeCalls(), ["detach 1", "disconnect"])
        open.onViewSize(10, 10)
        open.terminal.send(txt: "x")
        listener.onState(state: .connecting)
        XCTAssertTrue(controller.connected)
        XCTAssertEqual(client.takeCalls(), [])
    }
}
