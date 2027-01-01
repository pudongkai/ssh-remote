import XCTest
@testable import SSHRemote

final class DataTests: XCTestCase {
    private let store = MemoryKeyValue()
    private var saved: [String] = []
    private var keys = 0
    private var secretsWork = true

    private func form(_ hosts: HostStore, _ initial: Host?) -> HostForm {
        HostForm(
            initial: initial, hosts: hosts, hasPassword: false,
            generateKey: {
                self.keys += 1
                return KeyPair(privateKeyPem: "private\(self.keys)", publicKey: "public\(self.keys)")
            },
            saveSecret: { _, kind, secret in
                self.saved.append("\(kind) \(secret)")
                return self.secretsWork
            })
    }

    private func host(_ id: String, address: String = "a", auth: AuthKind = .key, publicKey: String? = nil, fingerprint: String? = nil) -> Host {
        Host(id: id, name: "", address: address, port: 22, user: "me", auth: auth, publicKey: publicKey, fingerprint: fingerprint)
    }

    func testHostsAreKept() {
        let hosts = HostStore(store)
        hosts.save(host("1", auth: .password))
        hosts.save(host("2", address: "mac.example", publicKey: "ssh-ed25519 AAAA", fingerprint: "SHA256:x"))
        hosts.setFingerprint("1", "SHA256:y")
        XCTAssertEqual(HostStore(store).hosts, hosts.hosts)
        XCTAssertEqual(HostStore(store).find("1")?.fingerprint, "SHA256:y")
        hosts.remove("1")
        XCTAssertEqual(HostStore(store).hosts.map(\.title), ["mac.example"])
    }

    func testNewHostGetsAKeyThatIsSavedOnce() {
        let hosts = HostStore(store)
        let form = form(hosts, nil)
        XCTAssertNotNil(form.problem)
        form.address = " mac.example "
        form.user = "me"
        XCTAssertNil(form.problem)
        XCTAssertTrue(form.save())
        XCTAssertTrue(form.save())
        XCTAssertEqual(hosts.hosts.count, 1)
        XCTAssertEqual(hosts.hosts[0].address, "mac.example")
        XCTAssertEqual(hosts.hosts[0].publicKey, "public1")
        XCTAssertEqual(saved, ["privateKey private1"])
        for port in ["", "0", "65536", "x"] {
            form.port = port
            XCTAssertNotNil(form.problem)
        }
    }

    func testAHostWithoutItsKeyIsNotSaved() {
        let hosts = HostStore(store)
        let form = form(hosts, nil)
        form.address = "a"
        form.user = "me"
        secretsWork = false
        XCTAssertFalse(form.save())
        XCTAssertTrue(form.saveFailed)
        XCTAssertEqual(hosts.hosts, [])
        secretsWork = true
        XCTAssertTrue(form.save())
        XCTAssertEqual(saved, ["privateKey private1", "privateKey private1"])
    }

    func testAnotherAddressIsAnotherHostKey() {
        let hosts = HostStore(store)
        hosts.save(host("1", publicKey: "public", fingerprint: "SHA256:x"))
        let form = form(hosts, hosts.find("1"))
        XCTAssertEqual(form.fingerprint, "SHA256:x")
        XCTAssertEqual(form.publicKey, "public")
        form.address = "b"
        XCTAssertTrue(form.save())
        XCTAssertNil(hosts.find("1")?.fingerprint)
        XCTAssertEqual(saved, [])
    }

    func testAPasswordIsRequiredOnce() {
        let form = form(HostStore(store), nil)
        form.address = "a"
        form.user = "me"
        form.auth = .password
        XCTAssertNotNil(form.problem)
        form.password = "secret"
        XCTAssertTrue(form.save())
        XCTAssertEqual(saved.last, "password secret")
    }

    func testDraftsBelongToASessionOfAHost() {
        let drafts = Drafts(store, hostId: "h")
        let other = Drafts(store, hostId: "other")
        drafts.set(1, "a")
        drafts.set(12, "b")
        other.set(1, "c")
        drafts.addWaiting(1, "x")
        drafts.addWaiting(1, "y")
        XCTAssertEqual(drafts.recoverWaiting(), [1])
        XCTAssertEqual(drafts.get(1), "x\ny\na")
        XCTAssertEqual(drafts.recoverWaiting(), [])
        XCTAssertEqual(drafts.keepOnly([1]), ["b"])
        XCTAssertEqual([drafts.get(12), drafts.get(1)], ["", "x\ny\na"])
        drafts.removeAll()
        XCTAssertEqual([drafts.get(1), other.get(1)], ["", "c"])
    }

    func testFilesAreKeptAndNotBackedUp() throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        let values = FileKeyValue(name: "test", directory: directory)
        values.set("a", "1")
        values.set("b", "2")
        values.set("a", nil)
        XCTAssertEqual(FileKeyValue(name: "test", directory: directory).keys, ["b"])
        let file = directory.appending(path: "test.json")
        XCTAssertEqual(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup, true)
    }

    func testSecretsAreReplacedAndRemoved() {
        let secrets = Secrets(service: "com.sshr.ios.tests")
        defer { secrets.removeAll() }
        XCTAssertTrue(secrets.save("h", .password, "one"))
        XCTAssertTrue(secrets.save("h", .password, "two"))
        XCTAssertTrue(secrets.save("other", .password, "three"))
        XCTAssertEqual(secrets.load("h", .password), "two")
        XCTAssertFalse(secrets.has("h", .privateKey))
        secrets.remove("h")
        XCTAssertFalse(secrets.has("h", .password))
        XCTAssertTrue(secrets.has("other", .password))
        secrets.removeAll()
        XCTAssertNil(secrets.load("other", .password))
    }

    func testHostsThatCannotBeReadAreKept() throws {
        store.set("hosts", #"[{"id":"h","auth":"agent"}]"#)
        let hosts = HostStore(store)
        XCTAssertEqual(hosts.hosts, [])
        hosts.save(host("1"))
        XCTAssertEqual(store.get("unreadable_hosts"), #"[{"id":"h","auth":"agent"}]"#)

        let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: directory) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("broken".utf8).write(to: directory.appending(path: "test.json"))
        FileKeyValue(name: "test", directory: directory).set("a", "1")
        XCTAssertEqual(try String(contentsOf: directory.appending(path: "test.json.unreadable"), encoding: .utf8), "broken")
    }

    @MainActor
    func testOnlyANewInstallationRemovesOldSecrets() {
        let secrets = Secrets(service: "com.sshr.ios.tests")
        defer { secrets.removeAll() }
        let settings = MemoryKeyValue()
        XCTAssertTrue(secrets.save("h", .password, "old"))
        _ = AppModel(hosts: store, settings: settings, drafts: MemoryKeyValue(), secrets: secrets)
        XCTAssertFalse(secrets.has("h", .password))
        XCTAssertTrue(secrets.save("h", .password, "new"))
        _ = AppModel(hosts: store, settings: settings, drafts: MemoryKeyValue(), secrets: secrets)
        store.set("hosts", "unreadable")
        _ = AppModel(hosts: store, settings: MemoryKeyValue(), drafts: MemoryKeyValue(), secrets: secrets)
        XCTAssertTrue(secrets.has("h", .password))
    }

    func testPathsAndAges() {
        XCTAssertEqual(shorten("/Users/me/demo", "/Users/me"), "~/demo")
        XCTAssertEqual(shorten("/Users/me", "/Users/me"), "~")
        XCTAssertEqual(shorten("/Users/mellow", "/Users/me"), "/Users/mellow")
        XCTAssertEqual(shorten("/tmp", ""), "/tmp")
        XCTAssertEqual(parentDirectory("/Users/me"), "/Users")
        XCTAssertEqual(parentDirectory("/Users/"), "/")
        XCTAssertNil(parentDirectory("/"))
        XCTAssertEqual(joinPath("/", "tmp"), "/tmp")
        XCTAssertEqual(joinPath("/a", "b"), "/a/b")
        XCTAssertEqual([5, 125, 7200, 200_000].map(age), ["刚刚", "2 分钟前", "2 小时前", "2 天前"])
    }
}

@MainActor
final class NetworkMonitorTests: XCTestCase {
    func testOneSwitchIsReportedOnce() {
        let thread = DirectThread()
        var changes = 0
        let monitor = NetworkMonitor(thread) { changes += 1 }
        monitor.update(7, "wifi")
        monitor.update(7, "wifi")
        thread.elapse()
        XCTAssertEqual(changes, 0)
        monitor.update(7, "none")
        monitor.update(7, "cellular")
        thread.elapse()
        XCTAssertEqual(changes, 1)
    }
}
