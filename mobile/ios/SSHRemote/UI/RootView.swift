import SwiftUI

/// A screen above the list of hosts.
private enum Route: Hashable {
    case editHost(String?)
    case licenses
    case sessions(HostController)
    case session(HostController, OpenSession)
    case progress(HostController, WatchedSession)
}

extension HostController: Hashable {
    nonisolated static func == (a: HostController, b: HostController) -> Bool { a === b }
    nonisolated func hash(into hasher: inout Hasher) { hasher.combine(ObjectIdentifier(self)) }
}

struct RootView: View {
    @EnvironmentObject private var app: AppModel
    @Environment(\.scenePhase) private var phase

    var body: some View {
        Group {
            if let controller = app.controller {
                ConnectedView(controller: controller, onOpen: { app.remember(session: $0?.id) })
            } else {
                Screens(controller: nil, open: nil, watched: nil)
            }
        }
        .tint(.brand)
        .onAppear(perform: app.start)
        .onChange(of: phase) { app.onScenePhase($0) }
    }
}

/// Follows what the controller of the connected host shows.
private struct ConnectedView: View {
    @ObservedObject var controller: HostController
    let onOpen: (OpenSession?) -> Void

    var body: some View {
        Screens(controller: controller, open: controller.open, watched: controller.watched)
            .onChange(of: controller.open, perform: onOpen)
            .hostDialogs(controller, active: !controller.choosing)
    }
}

private struct Screens: View {
    @EnvironmentObject private var app: AppModel
    let controller: HostController?
    let open: OpenSession?
    let watched: WatchedSession?

    var body: some View {
        NavigationStack(path: Binding(get: { path }, set: goBack)) {
            HostListView().navigationDestination(for: Route.self) { route in
                switch route {
                case .editHost(let id): HostEditView(app, id)
                case .licenses: LicensesView()
                case .sessions(let controller): SessionListView(controller: controller)
                case .session(let controller, let session): SessionView(controller: controller, session: session)
                case .progress(let controller, let watched): SessionProgressView(controller: controller, watched: watched)
                }
            }
        }
    }

    private var path: [Route] {
        switch app.screen {
        case .hosts: return []
        case .editHost(let id): return [.editHost(id)]
        case .licenses: return [.licenses]
        case .sessions:
            guard let controller else { return [] }
            if let open { return [.sessions(controller), .session(controller, open)] }
            if let watched { return [.sessions(controller), .progress(controller, watched)] }
            return [.sessions(controller)]
        }
    }

    /// The stack itself only removes screens.
    private func goBack(_ new: [Route]) {
        if new.isEmpty {
            if app.screen != .hosts { app.show(.hosts) }
        } else if new.count < path.count {
            controller?.closeSession()
            controller?.stopWatching()
        }
    }
}
