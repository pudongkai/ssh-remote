import Foundation

/// Where terminals and the state of the screens live.
protocol MainThread: Sendable {
    /// Runs `action` there and waits for it. Not to be called there.
    func run(_ action: @escaping @MainActor () -> Void)

    func post(_ action: @escaping @MainActor () -> Void)

    /// Runs `action` after a while; the result cancels that.
    func postDelayed(_ seconds: Double, _ action: @escaping @MainActor () -> Void) -> () -> Void
}

struct AppMainThread: MainThread {
    func run(_ action: @escaping @MainActor () -> Void) {
        DispatchQueue.main.sync { MainActor.assumeIsolated(action) }
    }

    func post(_ action: @escaping @MainActor () -> Void) {
        DispatchQueue.main.async { MainActor.assumeIsolated(action) }
    }

    func postDelayed(_ seconds: Double, _ action: @escaping @MainActor () -> Void) -> () -> Void {
        let item = DispatchWorkItem { MainActor.assumeIsolated(action) }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: item)
        return { item.cancel() }
    }
}
