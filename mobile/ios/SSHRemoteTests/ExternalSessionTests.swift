import XCTest
@testable import SSHRemote

private extension HostController {
    func online() { onState(.connected(hostVersion: "0.4.1+external-sessions", homeDir: "/Users/me", user: "me")) }
    var texts: [String] { watched!.entries.map(\.item.text) }
}

/// Claude sessions that run elsewhere on the host.
@MainActor
final class ExternalSessionTests: XCTestCase {
    private let client = FakeClient()
    private let info = externalInfo("a", pid: 5)
    private var listener: Listener!

    private func online(_ external: [ExternalInfo]? = nil) -> HostController {
        let controller = HostController(
            host: Host(id: "h", name: "", address: "mac", port: 22, user: "me", auth: .key),
            drafts: Drafts(MemoryKeyValue(), hostId: "h"), mainThread: DirectThread(), fontSize: { 12 }, onTrusted: { _ in },
            makeClient: {
                self.listener = $0
                return self.client
            })
        controller.online()
        controller.onSessions([sessionInfo(1)])
        listener.onExternal(sessions: external ?? [info])
        client.calls = []
        return controller
    }

    private func update(_ texts: [String], _ state: ProgressState = .live, cleared: Bool = false, dropped: UInt32 = 0, pid: UInt32 = 5) -> ProgressUpdate {
        ProgressUpdate(
            process: ExternalProcess(pid: pid, startedAt: 1), state: state, cleared: cleared, dropped: dropped,
            added: texts.map { ProgressItem(at: 0, kind: .assistant, text: $0) })
    }

    func testShowsTheProgressOfOneProcess() {
        let controller = online([info, externalInfo("b", pid: 6)])
        controller.watch(info)
        XCTAssertEqual(client.takeCalls(), ["watch 5"])
        XCTAssertNil(controller.watched!.state)
        listener.onProgress(update: update(["one", "two"], cleared: true))
        listener.onProgress(update: update(["three"], dropped: 1))
        listener.onProgress(update: update([], .ended, cleared: true, pid: 6))
        XCTAssertEqual(controller.texts, ["two", "three"])
        XCTAssertEqual(controller.watched!.entries.map(\.id), [1, 2])
        XCTAssertEqual(controller.watched!.state, .live)
        // More may be dropped than is on screen.
        listener.onProgress(update: update(["four"], dropped: 5))
        XCTAssertEqual(controller.texts, ["four"])

        controller.stopWatching()
        listener.onProgress(update: update(["late"]))
        XCTAssertNil(controller.watched)
        XCTAssertEqual(client.takeCalls(), ["stop watching"])
    }

    func testWhatWasShownStaysAfterTheProcessHasEnded() {
        let controller = online()
        controller.watch(info)
        controller.onProgress(update(["one"], cleared: true))
        XCTAssertTrue(controller.watched!.canBeContinued)
        controller.onExternal([externalInfo("a", pid: 5, blocked: "被暂停")])
        XCTAssertFalse(controller.watched!.canBeContinued)
        XCTAssertEqual(client.takeCalls(), ["watch 5"])
        controller.onExternal([])
        XCTAssertFalse(controller.watched!.canBeContinued)
        controller.onProgress(update([], .ended))
        XCTAssertEqual(controller.texts, ["one"])
        XCTAssertEqual(controller.watched!.info.session.title, "demo")
        XCTAssertEqual(client.takeCalls(), ["history"], "the history has it now")
    }

    func testASessionThatWasContinuedIsOpened() {
        let controller = online()
        controller.watch(info)
        controller.takeOver()
        controller.takeOver()
        XCTAssertEqual(controller.continuing, "a")
        XCTAssertEqual(client.takeCalls(), ["watch 5", "take over a 5 48x30"])
        controller.onSessions([sessionInfo(1), sessionInfo(2, kind: .claude, claudeSessionId: "a")])
        controller.onOpened(sessionInfo(2, claudeSessionId: "a"))
        XCTAssertNil(controller.continuing)
        XCTAssertNil(controller.watched)
        XCTAssertEqual(controller.open?.id, 2)
        XCTAssertEqual(client.takeCalls(), ["history", "stop watching"])
    }

    func testASessionThatCouldNotBeContinuedCanBeTriedAgain() {
        let controller = online()
        controller.watch(info)
        controller.takeOver()
        listener.onTakeOverFailed(claudeSessionId: "b", message: "another one")
        XCTAssertEqual(controller.continuing, "a")
        listener.onTakeOverFailed(claudeSessionId: "a", message: "还没有退出")
        XCTAssertEqual(controller.error, "还没有退出")
        XCTAssertNil(controller.continuing)
        XCTAssertNotNil(controller.watched)
    }

    func testTheWaitForASessionToBeContinuedSurvivesALostConnection() {
        let controller = online()
        controller.watch(info)
        controller.takeOver()
        controller.onState(.reconnecting(reason: "连接已断开"))
        _ = client.takeCalls()
        controller.takeOver()
        controller.online()
        controller.takeOver()
        XCTAssertEqual(controller.continuing, "a")
        XCTAssertEqual(client.takeCalls(), ["history"], "not asked twice")
        controller.onTakeOverFailed("a", "没有收到继续的结果")
        XCTAssertNil(controller.continuing)
        XCTAssertEqual(controller.error, "没有收到继续的结果")
        client.online = false
        controller.takeOver()
        XCTAssertNil(controller.continuing)
        XCTAssertTrue(controller.error!.contains("没有连接"))
    }

    func testAContinuedSessionDoesNotTakeTheScreenFromAnotherOne() {
        let other = externalInfo("b", pid: 6)
        let elsewhere: [(HostController) -> Void] = [
            { $0.openSession(1) }, { $0.watch(other) }, { $0.stopWatching(); $0.chooseDirectory() },
        ]
        for go in elsewhere {
            let controller = online([info, other])
            controller.watch(info)
            controller.takeOver()
            go(controller)
            _ = client.takeCalls()
            let (open, watched, choosing) = (controller.open, controller.watched, controller.choosing)
            controller.onOpened(sessionInfo(2, claudeSessionId: "a"))
            XCTAssertEqual(client.takeCalls(), ["detach 2"])
            XCTAssertTrue(controller.open === open && controller.watched === watched && controller.choosing == choosing)
            XCTAssertNil(controller.continuing)
            XCTAssertTrue(controller.news!.contains("已经在 sshr 里继续"))
            controller.openSession(2)
            XCTAssertNil(controller.news)
        }
    }

    func testASessionResumedByHandIsNotTakenForTheOneBeingContinued() {
        let controller = online()
        controller.watch(info)
        controller.takeOver()
        controller.onState(.reconnecting(reason: "连接已断开"))
        controller.online()
        controller.onExternal([])
        controller.stopWatching()
        controller.resume(HistoryItem(claudeSessionId: "a", cwd: "/work", title: "title", updatedAt: 0, activeSession: nil))
        XCTAssertNil(controller.continuing)
        _ = client.takeCalls()
        controller.onOpened(sessionInfo(2, claudeSessionId: "a"))
        XCTAssertEqual(controller.open?.id, 2)
        XCTAssertNil(controller.news)
        XCTAssertEqual(client.takeCalls(), [])
    }

    func testAContinuedSessionIsOpenedFromTheList() {
        let controller = online()
        controller.watch(info)
        controller.takeOver()
        controller.stopWatching()
        controller.onOpened(sessionInfo(2, claudeSessionId: "a"))
        XCTAssertEqual(controller.open?.id, 2)
    }

    func testSessionsRunningElsewhereAreShownInsteadOfResumed() {
        let controller = online()
        let item = { HistoryItem(claudeSessionId: $0, cwd: "/work", title: "title", updatedAt: 0, activeSession: nil) }
        controller.resume(item("a"))
        XCTAssertEqual(controller.watched?.info.session.process.pid, 5)
        controller.stopWatching()
        controller.onSessions([sessionInfo(1, .lost, claudeSessionId: "a"), sessionInfo(2, .lost)])
        controller.restart(1)
        XCTAssertEqual(client.takeCalls(), ["watch 5", "stop watching", "history", "watch 5"])
        controller.stopWatching()
        controller.restart(2)
        XCTAssertEqual(client.takeCalls(), ["stop watching", "restart 2"])
        controller.onError(.io, "x")
        controller.resume(item("c"))
        XCTAssertEqual(client.takeCalls(), ["create claude /work c 48x30"])
    }

    func testASessionAndProgressAreNeverOpenTogether() {
        let controller = online()
        controller.openSession(1)
        controller.watch(info)
        XCTAssertNil(controller.open)
        controller.openSession(1)
        XCTAssertNil(controller.watched)
        XCTAssertEqual(client.takeCalls(), ["detach 1", "watch 5", "stop watching"])
        controller.watch(info)
        controller.close()
        XCTAssertNil(controller.watched)
    }

    func testMarksPastSessionsThatRunOnSshr() {
        let controller = online()
        let item = { HistoryItem(claudeSessionId: $0, cwd: "/Users/me/demo", title: "title", updatedAt: 40, activeSession: $1) }
        XCTAssertNil(controller.sessionOf(item("a", nil)))
        XCTAssertEqual(historyDetail(item("a", nil), now: 100, running: false, "/Users/me"), "1 分钟前 · ~/demo")
        for _ in 0..<2 { controller.onSessions([sessionInfo(1), sessionInfo(2, kind: .claude, claudeSessionId: "a"), sessionInfo(3, .lost)]) }
        XCTAssertEqual(client.takeCalls(), ["history"], "asked again when one starts")
        XCTAssertEqual(controller.sessionOf(item("a", 2)), 2)
        XCTAssertNil(controller.sessionOf(item("a", 3)), "ended since")
        XCTAssertEqual(historyDetail(item("a", nil), now: 100, running: true, "/Users/me"), "运行中 · 1 分钟前 · ~/demo")
    }

    func testDescribesWhereASessionRuns() {
        XCTAssertEqual(externalDetail(info, "/Users/me"), "终端 · 空闲 · ~/demo")
    }
}
