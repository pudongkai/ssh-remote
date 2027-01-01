import SwiftUI
import UIKit

/// What is on screen below the session, which `HostController.open` tells.
enum Screen: Equatable {
    case hosts
    case editHost(String?)
    case licenses
    /// `AppModel.controller` is connected to the host.
    case sessions
}

/// State of the app: the hosts, the connection, and which screen is shown.
@MainActor
final class AppModel: ObservableObject {
    private static let fontSizes = 6...30
    private static let installedKey = "installed"
    private static let lastHostKey = "last_host"
    private static let lastSessionKey = "last_session"
    private static let fontSizeKey = "terminal_font_size"

    let hosts: HostStore
    let secrets: Secrets

    @Published private(set) var screen = Screen.hosts
    @Published private(set) var controller: HostController?
    /// Why a host could not be opened.
    @Published private(set) var problem: String?
    /// Of the terminal, in points.
    @Published private(set) var fontSize = 12

    private let settings: KeyValue
    private let draftStore: KeyValue
    private var network: NetworkMonitor?
    private var inBackground = false

    init(hosts: KeyValue, settings: KeyValue, drafts: KeyValue, secrets: Secrets) {
        self.hosts = HostStore(hosts)
        self.settings = settings
        self.secrets = secrets
        draftStore = drafts
        // The first start of an installation: secrets can only be from one that was deleted.
        if settings.get(Self.installedKey) == nil {
            if hosts.keys.isEmpty { secrets.removeAll() }
            settings.set(Self.installedKey, "1")
        }
        fontSize = settings.get(Self.fontSizeKey).flatMap(Int.init).map(Self.allowed) ?? fontSize
    }

    /// To be called when the app starts. If the system, or the user, ended it, goes back to where the user was.
    func start() {
        guard network == nil else { return }
        initLogging(sink: SystemLog())
        network = NetworkMonitor(AppMainThread()) { [weak self] in self?.controller?.networkChanged() }
        let session = settings.get(Self.lastSessionKey).flatMap(UInt64.init)
        guard let host = settings.get(Self.lastHostKey).flatMap(hosts.find) else { return }
        log.info("back to host \(host.id, privacy: .public), session \(session ?? 0)")
        openHost(host, openFirst: session)
    }

    /// Remembers what `start` goes back to. The app may end without notice, so this happens at every change.
    func remember(session: UInt64?) {
        settings.set(Self.lastHostKey, controller?.host.id)
        settings.set(Self.lastSessionKey, controller == nil ? nil : session.map { "\($0)" })
    }

    func show(_ new: Screen) {
        if new != .sessions {
            controller?.close()
            controller = nil
            remember(session: nil)
        }
        problem = nil
        screen = new
    }

    /// Connects to a host and shows its sessions, or the session `openFirst` if it still exists.
    func openHost(_ host: Host, openFirst: UInt64? = nil) {
        show(.hosts)
        guard let auth = auth(host) else { return }
        let config = Config(
            host: host.address, port: UInt16(host.port), user: host.user, auth: auth, hostKey: host.fingerprint,
            deviceName: Self.deviceName)
        do {
            let new = try HostController(
                host: host, drafts: Drafts(draftStore, hostId: host.id), mainThread: AppMainThread(), openFirst: openFirst,
                fontSize: { [weak self] in self?.fontSize ?? 12 },
                onTrusted: { [hosts] in hosts.setFingerprint(host.id, $0) },
                makeClient: { try Client(config: config, listener: $0) })
            log.info("connecting to host \(host.id, privacy: .public), port \(host.port), \(host.auth.rawValue, privacy: .public)")
            controller = new
            screen = .sessions
            remember(session: openFirst)
            new.connect()
        } catch {
            log.error("cannot connect to host \(host.id, privacy: .public): \(error, privacy: .public)")
            problem = "“\(host.title)”的密钥无法使用，请在“修改”里重新生成。"
        }
    }

    private func auth(_ host: Host) -> Auth? {
        switch host.auth {
        case .key:
            if let key = secrets.load(host.id, .privateKey) { return .key(privateKeyPem: key) }
            problem = "“\(host.title)”的密钥读不出来，请在“修改”里重新生成。"
        case .password:
            if let password = secrets.load(host.id, .password) { return .password(password: password) }
            problem = "“\(host.title)”没有保存密码，请在“修改”里填写。"
        }
        return nil
    }

    func removeHost(_ host: Host) {
        hosts.remove(host.id)
        secrets.remove(host.id)
        Drafts(draftStore, hostId: host.id).removeAll()
    }

    func zoom(_ step: Int) {
        fontSize = Self.allowed(fontSize + step)
        settings.set(Self.fontSizeKey, "\(fontSize)")
        controller?.open?.terminal.fontSize = fontSize
    }

    private static func allowed(_ size: Int) -> Int { min(max(size, fontSizes.lowerBound), fontSizes.upperBound) }

    func onScenePhase(_ phase: ScenePhase) {
        switch phase {
        case .active:
            if inBackground { controller?.onForeground() }
            inBackground = false
        case .background: inBackground = true
        default: break
        }
    }

    /// Like `iPhone17,3`; the name the user gave the device is not available to apps.
    static let deviceName: String = {
        if let simulated = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] { return simulated }
        var system = utsname()
        uname(&system)
        return withUnsafeBytes(of: &system.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }()
}

private final class SystemLog: LogSink {
    func log(line: String) { SSHRemote.log.info("core: \(line)") }
}
