import Foundation
import Network

/// Tells when a network came or went. Wi-Fi and mobile data are also watched
/// on their own: with a VPN, the default route stays the same while the
/// network below it changes.
@MainActor
final class NetworkMonitor {
    private static let settle = 0.3

    private let mainThread: MainThread
    private let onChange: () -> Void
    private let monitors = [NWPathMonitor(), NWPathMonitor(requiredInterfaceType: .wifi), NWPathMonitor(requiredInterfaceType: .cellular)]
    private var known: [Int: String] = [:]
    private var cancel: (() -> Void)?

    init(_ mainThread: MainThread, onChange: @escaping () -> Void) {
        self.mainThread = mainThread
        self.onChange = onChange
        for (index, monitor) in monitors.enumerated() {
            monitor.pathUpdateHandler = { [weak self] path in
                let state = "\(path.status) \(path.availableInterfaces.map(\.name)) \(path.gateways)"
                mainThread.post { self?.update(index, state) }
            }
            monitor.start(queue: .main)
        }
    }

    /// The first report of a monitor tells what is there already.
    func update(_ monitor: Int, _ state: String) {
        let before = known.updateValue(state, forKey: monitor)
        guard let before, before != state else { return }
        // One switch causes several reports.
        cancel?()
        cancel = mainThread.postDelayed(Self.settle, onChange)
    }
}
